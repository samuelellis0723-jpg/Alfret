"""Modela a Alfred desde cero y exporta alfred.glb (Blender 4.x).
Uso:  blender --background --python build_alfred_glb.py
"""
import os
import math
import bpy
import bmesh
from mathutils import Vector, Matrix
from mathutils.bvhtree import BVHTree

OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "alfred.glb")
V = Vector
bpy.ops.wm.read_factory_settings(use_empty=True)
COLL = bpy.context.scene.collection
GROUPS = {"Cuerpo": [], "Cabeza": [], "Bigote": []}


# ---------------------------------------------------------------- materiales
def lin(c):
    c /= 255
    return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4


def rgba(h):
    return (lin(int(h[0:2], 16)), lin(int(h[2:4], 16)), lin(int(h[4:6], 16)), 1.0)


def pbr(name, color, rough=0.5, metal=0.0, coat=0.0, spec=None, emit=None, strength=0.0):
    """Principled BSDF seguro: solo asigna los inputs que existan."""
    m = bpy.data.materials.new(name)
    m.use_nodes = True
    bsdf = next(n for n in m.node_tree.nodes if n.type == "BSDF_PRINCIPLED")

    def put(names, value):
        for n in names:
            socket = bsdf.inputs.get(n)
            if socket is not None:
                socket.default_value = value
                return

    put(["Base Color"], rgba(color))
    put(["Roughness"], rough)
    put(["Metallic"], metal)
    put(["Coat Weight", "Clearcoat"], coat)
    if spec is not None:
        put(["Specular IOR Level", "Specular"], spec)
    if emit:
        put(["Emission Color", "Emission"], rgba(emit))
        put(["Emission Strength"], strength)
    return m


WHITE = pbr("casco_blanco", "ECEDEF", 0.28, coat=0.5)
SEAM = pbr("junta_casco", "AEB2B8", 0.5)
SKIN = pbr("piel", "FFFFFF", 0.55)
HAIR = pbr("pelo_gris", "B9BABE", 0.6)
BLACK = pbr("frac_negro", "1C1D20", 0.6, spec=0.35)
SATIN = pbr("solapa_saten", "26272C", 0.42, spec=0.4)
VEST = pbr("chaleco", "222327", 0.78, spec=0.25)
SHIRT = pbr("camisa", "F2F2F0", 0.65)
TOWEL = pbr("toalla", "ECEBE8", 0.9, spec=0.2)
PANTS = pbr("pantalon", "131417", 0.7, spec=0.25)
STRIPE = pbr("raya", "3C3E45", 0.7)
SHOE = pbr("zapato", "121214", 0.38, coat=0.15)
NECK = pbr("cuello_robot", "222326", 0.35, metal=0.6)
GOLD = pbr("oro", "B8934E", 0.3, metal=1.0)
FRAME = pbr("montura", "2E261A", 0.35, metal=1.0)
GLOW = pbr("aro_luz", "FFC872", 0.4, emit="FFB85C", strength=2.2)
EDGE = pbr("ribete", "45474E", 0.55)
EYEW = pbr("ojo_borde", "CDBBB0", 0.2)
IRIS = pbr("iris", "54455F", 0.12, coat=0.6)
PUPIL = pbr("pupila", "09070B", 0.06, coat=1.0)
SHINE = pbr("brillo", "FFFFFF", 0.2, emit="FFFFFF", strength=1.0)
ROBOT = pbr("guante", "E6E8EB", 0.3, coat=0.3)

# la piel usa color por vértice (para las mejillas)
_nt = SKIN.node_tree
_vc = _nt.nodes.new("ShaderNodeVertexColor")
_vc.layer_name = "Col"
_nt.links.new(_vc.outputs["Color"],
              next(n for n in _nt.nodes if n.type == "BSDF_PRINCIPLED").inputs["Base Color"])


# ---------------------------------------------------------------- geometría
def obj(verts, faces, mat, group="Cuerpo", solid=0.0, subdiv=0, name="p"):
    me = bpy.data.meshes.new(name)
    me.from_pydata([tuple(v) for v in verts], [], faces)
    me.update()
    bm = bmesh.new()
    bm.from_mesh(me)
    bmesh.ops.remove_doubles(bm, verts=bm.verts, dist=1e-5)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    bm.to_mesh(me)
    bm.free()
    me.materials.append(mat)
    o = bpy.data.objects.new(name, me)
    COLL.objects.link(o)
    if solid:
        md = o.modifiers.new("solid", "SOLIDIFY")
        md.thickness = solid
        md.offset = 0
    if subdiv:
        md = o.modifiers.new("sub", "SUBSURF")
        md.levels = md.render_levels = subdiv
    GROUPS[group].append(o)
    return o


def grid(rows, mat, group="Cuerpo", closed=False, caps=False, **kw):
    """Superficie a partir de filas de puntos con igual longitud."""
    n = len(rows[0])
    verts = [p for r in rows for p in r]
    faces = []
    for i in range(len(rows) - 1):
        for j in range(n if closed else n - 1):
            a, b = i * n + j, i * n + (j + 1) % n
            faces.append((a, b, b + n, a + n))
    if caps:
        faces.append(tuple(range(n)))
        faces.append(tuple(range((len(rows) - 1) * n, len(rows) * n)))
    return obj(verts, faces, mat, group, **kw)


def spow(v, e):
    return math.copysign(abs(v) ** e, v)


def ellip(c, r, mat, group="Cuerpo", nu=14, nv=8, e=2.0, rot=None):
    """Elipsoide (e=2) o caja redondeada (e>2)."""
    rows, k = [], 2.0 / e
    for i in range(nv + 1):
        v = -math.pi / 2 + math.pi * i / nv
        row = []
        for j in range(nu):
            u = 2 * math.pi * j / nu
            p = V((r[0] * spow(math.cos(v), k) * spow(math.cos(u), k),
                   r[1] * spow(math.cos(v), k) * spow(math.sin(u), k),
                   r[2] * spow(math.sin(v), k)))
            if rot:
                p = rot @ p
            row.append(V(c) + p)
        rows.append(row)
    return grid(rows, mat, group, closed=True)


def catmull(pts, steps):
    p = [V(pts[0])] + [V(q) for q in pts] + [V(pts[-1])]
    out = []
    for i in range(1, len(p) - 2):
        for s in range(steps):
            t = s / steps
            out.append(0.5 * ((2 * p[i]) + (-p[i - 1] + p[i + 1]) * t
                              + (2 * p[i - 1] - 5 * p[i] + 4 * p[i + 1] - p[i + 2]) * t * t
                              + (-p[i - 1] + 3 * p[i] - 3 * p[i + 1] + p[i + 2]) * t ** 3))
    out.append(V(pts[-1]))
    return out


def tube(pts, radii, mat, group="Cuerpo", sides=10, steps=4, flat=1.0, grooves=0.0, closed=False):
    """Tubo suave; radii se interpola a lo largo del recorrido."""
    path = catmull(list(pts) + ([pts[0]] if closed else []), steps)
    n, rows = len(path), []
    normal = None
    for i, p in enumerate(path):
        d = (path[min(i + 1, n - 1)] - path[max(i - 1, 0)]).normalized()
        if normal is None:
            ref = V((0, -1, 0)) if abs(d.y) < 0.9 else V((1, 0, 0))
            normal = (ref - d * ref.dot(d)).normalized()
        else:
            normal = (normal - d * normal.dot(d)).normalized()
        side = d.cross(normal).normalized()
        f = i / (n - 1) * (len(radii) - 1)
        a = min(int(f), len(radii) - 2)
        r = radii[a] + (radii[a + 1] - radii[a]) * (f - a)
        row = []
        for j in range(sides):
            ang = 2 * math.pi * j / sides
            g = 1.0 + grooves * math.sin(ang * 6 + i * 0.25)
            row.append(p + (normal * math.cos(ang) * flat + side * math.sin(ang)) * r * g)
        rows.append(row)
    return grid(rows, mat, group, closed=True, caps=not closed)


def ring(c, axis, radius, thick, mat, group="Cuerpo", seg=32, sides=8):
    axis = V(axis).normalized()
    a = axis.orthogonal().normalized()
    b = axis.cross(a)
    rows = []
    for i in range(seg + 1):
        t = 2 * math.pi * i / seg
        out = a * math.cos(t) + b * math.sin(t)
        rows.append([V(c) + out * radius + (out * math.cos(s) + axis * math.sin(s)) * thick
                     for s in [2 * math.pi * j / sides for j in range(sides)]])
    return grid(rows, mat, group, closed=True)


def disc(c, axis, radius, depth, mat, group="Cuerpo", seg=20, bevel=0.012):
    """Cilindro con canto redondeado."""
    axis = V(axis).normalized()
    a = axis.orthogonal().normalized()
    b = axis.cross(a)
    prof = [(0.001, -depth / 2), (radius - bevel, -depth / 2), (radius - bevel * 0.3, -depth / 2 + bevel * 0.3),
            (radius, -depth / 2 + bevel), (radius, depth / 2 - bevel),
            (radius - bevel * 0.3, depth / 2 - bevel * 0.3), (radius - bevel, depth / 2), (0.001, depth / 2)]
    rows = [[V(c) + axis * h + (a * math.cos(t) + b * math.sin(t)) * r
             for t in [2 * math.pi * j / seg for j in range(seg)]] for r, h in prof]
    return grid(rows, mat, group, closed=True, caps=True)


# ---------------------------------------------------------------- CABEZA
HZ, HA, HB, HC = 1.41, 0.315, 0.28, 0.29      # centro y radios del casco
FA, FC, FZ = 0.264, 0.208, 1.375              # abertura del rostro
NH, NY = 2.5, 2.3                             # redondez


def rim(t):
    """Punto del borde de la abertura para el ángulo t."""
    x = FA * spow(math.cos(t), 2 / 2.7)
    z = FC * spow(math.sin(t), 2 / 2.7)
    rho = (abs(x / HA) ** NH + abs((FZ + z - HZ) / HC) ** NH) ** (1 / NH)
    y = -HB * max(0.0, 1 - rho ** NY) ** (1 / NY)
    return V((x, y, FZ + z)), rho


def face_y(x, z):
    dx, dz = x / FA, (z - FZ) / FC
    rho = (abs(dx) ** 2.7 + abs(dz) ** 2.7) ** (1 / 2.7)
    if rho < 1e-6:
        return -0.268
    t = math.atan2(spow(dz / rho, 2.7 / 2), spow(dx / rho, 2.7 / 2))
    edge = rim(t)[0].y + 0.014
    return -0.268 + (edge + 0.268) * min(rho, 1.0) ** 3


SEG = 40
angles = [2 * math.pi * i / SEG for i in range(SEG)]

# casco: del borde del rostro hasta la nuca
rows = []
for k in range(16):
    u = k / 15
    row = []
    for t in angles:
        p, rho = rim(t)
        d = (p.x / (HA * rho), (p.z - HZ) / (HC * rho)) if rho else (0, 0)
        y = p.y + (HB - p.y) * (1 - math.cos(math.pi * u)) / 2
        r = max(0.0, 1 - abs(y / HB) ** NY) ** (1 / NY)
        if k == 0:
            row.append(p)
        else:
            w = max(0.0, 1 - u * 3)          # transición suave desde el borde
            row.append(V((d[0] * HA * r * (1 - w) + p.x * w, y, HZ + d[1] * HC * r * (1 - w) + (p.z - HZ) * w)))
    rows.append(row)
helmet = grid(rows, WHITE, "Cabeza", closed=True)
# labio redondeado de la abertura
tube([rim(t)[0] for t in angles[::2]], [0.011, 0.011], WHITE, "Cabeza", sides=6, steps=2, closed=True)
tube([rim(t)[0] * 1.0 + V((-rim(t)[0].x * 0.035, 0.006, -(rim(t)[0].z - FZ) * 0.045)) for t in angles[::2]],
     [0.004, 0.004], GOLD, "Cabeza", sides=4, steps=2, closed=True)

# rostro
rows = []
for k in range(12):
    s = max(k / 11, 0.001)
    row = []
    for t in angles:
        p = rim(t)[0]
        x, z = p.x * s, FZ + (p.z - FZ) * s
        row.append(V((x, face_y(x, z), z)))
    rows.append(row)
face = grid(rows, SKIN, "Cabeza", closed=True)

# color de piel + mejillas
skin, pink = V(rgba("EBC68C")[:3]), V(rgba("E99A92")[:3])
col = face.data.color_attributes.new("Col", "FLOAT_COLOR", "POINT")
for i, v in enumerate(face.data.vertices):
    d = min(math.hypot((abs(v.co.x) - 0.188) / 0.058, (v.co.z - 1.285) / 0.036), 1.0)
    w = (1 - d * d) ** 1.3 * 0.85
    col.data[i].color = (*skin.lerp(pink, w), 1)

# línea del panel superior y junta trasera
_tree = BVHTree.FromPolygons([v.co.copy() for v in helmet.data.vertices],
                             [tuple(p.vertices) for p in helmet.data.polygons])


def on_helmet(x, y):
    """Proyecta un punto sobre la parte superior del casco."""
    return _tree.ray_cast(V((x, y, 2.5)), V((0, 0, -1)))[0]


tube([on_helmet(*p) for p in [(-0.14, -0.09), (-0.1, -0.15), (0, -0.17), (0.1, -0.15), (0.14, -0.09),
                              (0.13, 0.08), (0, 0.13), (-0.13, 0.08)]],
     [0.0022, 0.0022], SEAM, "Cabeza", sides=5, steps=5, closed=True)

def on_back(x, z):
    hit = _tree.ray_cast(V((x, 2.0, z)), V((0, -1, 0)))[0]
    if hit is None:                    # fuera de la silueta: punto más cercano del casco
        hit = _tree.find_nearest(V((x, HB, z)))[0]
    return hit + V((0, 0.001, 0))


panel = [(-0.165, 1.62), (-0.17, 1.50), (-0.165, 1.37), (-0.13, 1.285), (-0.06, 1.26), (0, 1.257),
         (0.06, 1.26), (0.13, 1.285), (0.165, 1.37), (0.17, 1.50), (0.165, 1.62), (0, 1.655)]
# se suaviza primero y se proyecta cada punto, para que la línea no se hunda en el casco
curve = catmull([(x, z, 0) for x, z in panel + panel[:1]], 7)[:-1]
tube([on_back(p.x, p.y) for p in curve], [0.0024, 0.0024], SEAM, "Cabeza", sides=5, steps=1, closed=True)
for s in (-1, 1):
    tube([on_back(s * x, z) for x, z in [(0.095, 1.268), (0.108, 1.22), (0.11, 1.195)]],
         [0.002, 0.002], SEAM, "Cabeza", sides=5, steps=4)

for s in (-1, 1):
    # auriculares
    disc((s * 0.318, 0.015, 1.372), (1, 0, 0), 0.132, 0.066, BLACK, "Cabeza")
    ring((s * 0.353, 0.015, 1.372), (1, 0, 0), 0.103, 0.0075, GLOW, "Cabeza", seg=28, sides=5)
    disc((s * 0.358, 0.015, 1.372), (1, 0, 0), 0.084, 0.022, SHOE, "Cabeza", seg=28, bevel=0.008)
    ring((s * 0.37, 0.015, 1.372), (1, 0, 0), 0.046, 0.004, BLACK, "Cabeza", seg=24, sides=5)
    # mechón de pelo: una sola masa ondulada pegada a la sien
    top = catmull([(-0.15, 1.535, 0), (-0.09, 1.605, 0), (0.0, 1.645, 0), (0.09, 1.625, 0), (0.16, 1.565, 0), (0.215, 1.50, 0)], 8)
    bot = catmull([(-0.15, 1.515, 0), (-0.09, 1.465, 0), (0.0, 1.49, 0), (0.09, 1.475, 0), (0.16, 1.46, 0), (0.215, 1.485, 0)], 8)
    NV, rows = 30, []
    for i, (a_, b_) in enumerate(zip(top, bot)):
        u = i / (len(top) - 1)
        row = []
        for j in range(NV + 1):
            v = j / NV
            y = a_.x + (b_.x - a_.x) * v
            z = a_.y + (b_.y - a_.y) * v - 0.042
            hit, nor = _tree.ray_cast(V((s * 2, y, z)), V((-s, 0, 0)))[:2]
            body = math.sin(math.pi * min(max(u * 0.92 + 0.04, 0), 1)) ** 0.6 * math.sin(math.pi * (v * 0.9 + 0.05)) ** 0.5
            wave = math.sin(2 * math.pi * (v * 4.2 - u * 1.3 + 0.25 * math.sin(u * 4)))
            h = 0.002 + body * (0.027 + 0.0045 * wave)
            row.append(hit + V((s * h, 0, h * 0.25 * (1 - v))))
        rows.append(row)
    grid(rows, HAIR, "Cabeza")

    # ojos
    ex, ez = s * 0.133, 1.384
    ey = face_y(ex, ez)
    ellip((ex, ey + 0.006, ez), (0.068, 0.021, 0.069), EYEW, "Cabeza", 14, 8)
    ellip((ex, ey - 0.006, ez), (0.059, 0.02, 0.061), IRIS, "Cabeza", 14, 8)
    ellip((ex, ey - 0.020, ez + 0.002), (0.042, 0.009, 0.044), PUPIL, "Cabeza", 20, 8)
    ellip((ex - 0.018, ey - 0.032, ez + 0.022), (0.011, 0.004, 0.012), SHINE, "Cabeza", 10, 6)
    ellip((ex + 0.020, ey - 0.028, ez - 0.012), (0.005, 0.003, 0.005), SHINE, "Cabeza", 8, 6)
    # cejas
    pts = [(s * x, face_y(s * x, z) - 0.006, z) for x, z in [(0.092, 1.488), (0.138, 1.510), (0.188, 1.489)]]
    tube(pts, [0.006, 0.012, 0.007], HAIR, "Cabeza", sides=8, flat=0.6)
    # gafas: aro y patilla
    gy = face_y(ex, ez) - 0.048
    ring((ex, gy, ez), (0, 1, 0), 0.085, 0.0065, FRAME, "Cabeza", seg=28, sides=5)
    tube([(s * 0.217, gy, ez + 0.006), (s * 0.245, gy + 0.025, ez + 0.006), (s * 0.262, -0.17, ez + 0.006)], [0.0048, 0.0035], GOLD, "Cabeza", sides=6)
gy = face_y(0.133, 1.384) - 0.048
tube([(-0.052, gy, 1.398), (0, gy - 0.006, 1.418), (0.052, gy, 1.398)], [0.005, 0.005], FRAME, "Cabeza", sides=6)
for o in GROUPS["Cabeza"]:
    if o.data.materials[0] == SKIN and "Col" not in o.data.color_attributes:
        c = o.data.color_attributes.new("Col", "FLOAT_COLOR", "POINT")
        for d in c.data:
            d.color = (*skin, 1)

# ---------------------------------------------------------------- BIGOTE
for s in (-1, 1):
    base = [(0.0, 1.293), (0.038, 1.294), (0.082, 1.274), (0.118, 1.268), (0.142, 1.292)]
    pts = [(s * x * 1.09, face_y(s * x, z) - (0.022 if x < 0.1 else 0.016), z) for x, z in base]
    tube(pts, [0.021, 0.035, 0.027, 0.015, 0.003], HAIR, "Bigote", sides=10, steps=3, flat=0.62, grooves=0.07)

# ---------------------------------------------------------------- CUERPO
SECT = [(0.575, 0.200, 0.128), (0.66, 0.196, 0.133), (0.78, 0.190, 0.138), (0.90, 0.203, 0.140),
        (1.00, 0.214, 0.130), (1.055, 0.185, 0.115), (1.095, 0.120, 0.095), (1.115, 0.060, 0.060)]
NT = 2.5
SECT = [(z, w, d * 1.16) for z, w, d in SECT]


def torso_wd(z):
    z = min(max(z, SECT[0][0]), SECT[-1][0])
    for (z0, w0, d0), (z1, w1, d1) in zip(SECT, SECT[1:]):
        if z <= z1:
            f = (z - z0) / (z1 - z0)
            return w0 + (w1 - w0) * f, d0 + (d1 - d0) * f


def front_y(x, z, off=0.0):
    w, d = torso_wd(z)
    r = min(abs(x) / w, 0.985)
    return -d * (1 - r ** NT) ** (1 / NT) - off


rows = []
for z, w, d in SECT:
    rows.append([V((w * spow(math.cos(t), 2 / NT), d * spow(math.sin(t), 2 / NT), z))
                 for t in [2 * math.pi * i / 40 for i in range(40)]])
grid(rows, BLACK, closed=True, caps=True)


def drape(profile, off, mat, nx=8, sub=2):
    """Pieza de ropa pegada al torso. profile = [(z, x_izq, x_der), ...]."""
    rows = []
    for (z0, a0, b0), (z1, a1, b1) in zip(profile, profile[1:]):
        for k in range(sub + 1):
            if rows and k == 0:
                continue
            f = k / sub
            z, a, b = z0 + (z1 - z0) * f, a0 + (a1 - a0) * f, b0 + (b1 - b0) * f
            rows.append([V((x, front_y(x, z, off), z)) for x in [a + (b - a) * j / nx for j in range(nx + 1)]])
    return grid(rows, mat, solid=0.006)


# chaleco, camisa y solapas
drape([(0.545, -0.012, 0.012), (0.585, -0.095, 0.095), (0.66, -0.11, 0.11), (0.86, -0.095, 0.095),
       (0.97, -0.11, 0.11), (1.03, -0.115, 0.115)], 0.006, VEST, nx=12)
drape([(0.875, -0.004, 0.004), (0.96, -0.047, 0.047), (1.05, -0.08, 0.08), (1.108, -0.07, 0.07)], 0.013, SHIRT, nx=12)
drape([(0.875, -0.005, 0.005), (1.075, -0.005, 0.005)], 0.017, SHIRT, nx=2, sub=10)
for s in (-1, 1):
    prof = [(0.66, 0.098, 0.104), (0.76, 0.064, 0.108), (0.875, 0.012, 0.122), (0.96, 0.050, 0.150),
            (0.985, 0.055, 0.128), (1.01, 0.064, 0.162), (1.07, 0.079, 0.135), (1.105, 0.062, 0.095)]
    drape([(z, min(s * a, s * b), max(s * a, s * b)) for z, a, b in prof], 0.021, SATIN, nx=5, sub=2)
    for side_i in (1, 2):
        tube([(s * p[side_i], front_y(p[side_i], p[0], 0.025), p[0]) for p in prof],
             [0.0028, 0.0028], EDGE, sides=5, steps=1)
    tube([(s * x, front_y(x, z, 0.010), z) for x, z in [(0.004, 0.55), (0.095, 0.587), (0.108, 0.66)]],
         [0.0025, 0.0025], EDGE, sides=5, steps=1)
    ellip((s * 0.166, 0.004, 0.992), (0.058, 0.092, 0.056), BLACK, nu=20, nv=12, e=2.4)
    # puntas del cuello de la camisa
    obj([(s * 0.008, -0.122, 1.112), (s * 0.084, -0.124, 1.118), (s * 0.052, -0.168, 1.076)],
        [(0, 1, 2)], SHIRT, solid=0.008)
    # tapa de bolsillo lateral
    drape([(0.695, min(s * 0.11, s * 0.172), max(s * 0.11, s * 0.172)),
           (0.718, min(s * 0.11, s * 0.172), max(s * 0.11, s * 0.172))], 0.011, SATIN, nx=5, sub=2)


def button(x, z, off, r, mat):
    y = front_y(x, z, off)
    disc((x, y, z), (0, 1, 0), r, 0.009, mat, seg=10, bevel=0.003)


for z in (0.985, 0.92):
    button(0.0, z, 0.026, 0.010, SHIRT)
for z in (0.79, 0.64):
    button(0.012, z, 0.014, 0.014, SATIN)
for z in (0.745, 0.67):
    button(-0.103, z, 0.028, 0.017, SATIN)

# pañuelo y bolsillo del pecho (lado izquierdo del personaje = +X)
drape([(0.905, 0.122, 0.180), (0.920, 0.124, 0.182)], 0.014, SATIN, nx=6, sub=1)
for a, b, c in [(0.126, 0.158, 0.146), (0.148, 0.178, 0.169)]:
    pts = [(a, 0.920), (b, 0.920), (c, 0.958)]
    obj([(x, front_y(x, z, 0.016), z) for x, z in pts], [(0, 1, 2)], SHIRT, solid=0.007)

# moño
BY = -0.170
for s in (-1, 1):
    rows = []
    for x, hz, hy in [(0.014, 0.017, 0.013), (0.04, 0.028, 0.019), (0.074, 0.04, 0.021), (0.09, 0.033, 0.009)]:
        rows.append([V((s * x, BY + hy * math.cos(t), 1.058 + hz * spow(math.sin(t), 0.8)))
                     for t in [2 * math.pi * i / 16 for i in range(16)]])
    grid(rows, SATIN, closed=True, caps=True)
ellip((0, BY - 0.006, 1.058), (0.022, 0.022, 0.025), SATIN, e=3.5)

# cuello robótico
disc((0, 0, 1.115), (0, 0, 1), 0.078, 0.09, NECK, seg=28)
for z in (1.105, 1.13):
    ring((0, 0, z), (0, 0, 1), 0.079, 0.007, BLACK, seg=28, sides=6)

# faldones del frac: continuos en la cintura, con abertura central abajo
for s in (-1, 1):
    shape = [(0.012, 0.385), (0.10, 0.34), (0.28, 0.30), (0.55, 0.30), (0.85, 0.335), (1.15, 0.41), (1.45, 0.50), (1.80, 0.61)]
    cols = []
    for phi, zb in shape:
        col_pts = []
        for k in range(10):
            f = k / 9
            z = 0.71 + (zb - 0.71) * f
            w, d = torso_wd(max(z, 0.66))
            flare = 1.012 + 0.09 * f
            col_pts.append(V((s * w * flare * spow(math.sin(phi), 2 / NT),
                              d * flare * spow(math.cos(phi), 2 / NT), z)))
        cols.append(col_pts)
    grid(cols, BLACK, solid=0.010, subdiv=1)
    disc((s * 0.07, -front_y(0.07, 0.70, 0.010), 0.70), (0, 1, 0), 0.020, 0.014, SATIN, seg=16, bevel=0.004)
    # costuras curvas de la espalda
    tube([(s * x, -front_y(x, z, 0.001), z) for x, z in [(0.165, 1.0), (0.11, 0.93), (0.078, 0.84), (0.068, 0.71)]],
         [0.0022, 0.0022], VEST, sides=5, steps=4)
tube([(x, -front_y(x, 0.71, 0.007), 0.71) for x in (-0.18, -0.12, -0.06, 0, 0.06, 0.12, 0.18)],
     [0.0025, 0.0025], VEST, sides=5, steps=3)
tube([(0, -front_y(0, z, 0.001), z) for z in (1.06, 0.98, 0.88, 0.76, 0.71)], [0.0022, 0.0022], VEST, sides=5, steps=3)

# cadera y piernas con rayas
ellip((0, 0, 0.565), (0.182, 0.128, 0.075), PANTS, nu=28, e=2.8)
LEG = [(0.085, 0.066, 0.070), (0.2, 0.068, 0.072), (0.36, 0.076, 0.080), (0.50, 0.086, 0.092), (0.60, 0.088, 0.098)]
for s in (-1, 1):
    def leg_pt(z, rx, ry, t, off=0.0, s=s):
        cx = s * (0.112 - 0.025 * (z - 0.085) / 0.515)
        return V((cx + (rx + off) * math.cos(t), (ry * 1.12 + off) * math.sin(t), z))

    grid([[leg_pt(z, rx, ry, 2 * math.pi * i / 28) for i in range(28)] for z, rx, ry in LEG],
         PANTS, closed=True, caps=True)
    for i in range(14):
        t = 2 * math.pi * (i + 0.5) / 14
        grid([[leg_pt(z, rx, ry, t - 0.022, 0.0016), leg_pt(z, rx, ry, t + 0.022, 0.0016)] for z, rx, ry in LEG],
             STRIPE)

    # zapatos: suela exactamente en z = 0
    cx = s * 0.122
    shoe = [(-0.175, 0.025, 0.035), (-0.16, 0.058, 0.055), (-0.11, 0.074, 0.068), (-0.04, 0.074, 0.090),
            (0.02, 0.066, 0.112), (0.075, 0.062, 0.108), (0.10, 0.038, 0.080)]
    for h0, h1, grow, mat in [(0.0, None, 1.07, BLACK), (0.018, "h", 1.0, SHOE)]:
        rows = []
        for y, w, h in shoe:
            top = 0.024 if h1 is None else h
            row = []
            for i in range(20):
                t = 2 * math.pi * i / 20
                zz = (top + h0) / 2 + (top - h0) / 2 * spow(math.sin(t), 0.6)
                xx = cx + w * grow * spow(math.cos(t), 0.75) + s * (-y) * 0.12
                row.append(V((xx, y * (1.03 if h1 is None else 1.0), zz)))
            rows.append(row)
        grid(rows, mat, closed=True, caps=True)
    tube([(cx + s * 0.014 + x, -0.115 + abs(x) * 0.25, z) for x, z in [(-0.07, 0.038), (-0.045, 0.064), (0, 0.072), (0.045, 0.064), (0.07, 0.038)]],
         [0.002, 0.002], NECK, sides=5, steps=4)
    for i in range(3):
        y = -0.07 + i * 0.027
        z = 0.083 + i * 0.011
        x = cx + s * (-y) * 0.12
        tube([(x - 0.032, y, z - 0.01), (x, y, z + 0.006), (x + 0.032, y, z - 0.01)], [0.0045, 0.0045], BLACK, sides=6)


def finger(pts, r, mat=ROBOT):
    """Dedo robótico: falanges blancas con juntas doradas."""
    for a, b in zip(pts, pts[1:]):
        a, b = V(a), V(b)
        d = b - a
        tube([a + d * 0.14, a + d * 0.5, b - d * 0.14], [r * 0.85, r, r * 0.85], mat, sides=5, steps=2)
    for p in pts[:-1]:
        ellip(p, (r * 0.72,) * 3, GOLD, nu=6, nv=4)
    ellip(V(pts[-1]) - (V(pts[-1]) - V(pts[-2])) * 0.14, (r * 0.85,) * 3, mat, nu=6, nv=4)


# brazo derecho relajado (-X)
tube([(-0.165, 0, 1.035), (-0.235, 0, 0.965), (-0.29, 0.005, 0.81), (-0.312, -0.01, 0.645)],
     [0.020, 0.064, 0.056, 0.050], BLACK, sides=18)
disc((-0.314, -0.011, 0.628), (-0.1, -0.05, -1), 0.044, 0.035, SHIRT, seg=20)
disc((-0.317, -0.013, 0.598), (-0.1, -0.05, -1), 0.030, 0.04, NECK, seg=16)
ellip((-0.322, -0.015, 0.542), (0.040, 0.052, 0.058), ROBOT, e=2.8)
for i, y in enumerate((-0.054, -0.027, 0.001, 0.028)):
    ln = 0.95 if i in (0, 3) else 1.07
    finger([(-0.328, y, 0.497), (-0.322, y - 0.002, 0.497 - 0.043 * ln), (-0.304, y - 0.003, 0.497 - 0.076 * ln)], 0.0135)
finger([(-0.29, -0.052, 0.555), (-0.275, -0.07, 0.515), (-0.272, -0.072, 0.48)], 0.016)
for z in (0.675, 0.705):
    disc((-0.362, -0.012, z), (1, 0, 0), 0.010, 0.012, SATIN, seg=10, bevel=0.003)

# brazo izquierdo flexionado (+X)
ELBOW, WRIST = V((0.325, -0.015, 0.775)), V((0.165, -0.185, 0.752))
tube([(0.165, 0, 1.035), (0.235, 0, 0.965), (0.318, 0.008, 0.83), ELBOW + V((0, -0.015, -0.02)),
      (0.262, -0.092, 0.752), WRIST], [0.020, 0.064, 0.060, 0.056, 0.050, 0.047], BLACK, sides=18)
fore = (WRIST - V((0.262, -0.092, 0.752))).normalized()
disc(WRIST + fore * 0.008, fore, 0.042, 0.03, SHIRT, seg=20)
disc(WRIST + fore * 0.035, fore, 0.029, 0.035, NECK, seg=16)
ellip((0.098, -0.222, 0.745), (0.058, 0.042, 0.064), ROBOT, e=3.0)
for z in (0.792, 0.761, 0.730, 0.699):
    finger([(0.068, -0.248, z), (0.028, -0.245, z), (0.022, -0.212, z)], 0.0155)
finger([(0.102, -0.222, 0.805), (0.065, -0.21, 0.822), (0.038, -0.208, 0.818)], 0.016)
for k in range(3):
    ellip((0.092 + k * 0.014, -0.265, 0.766 - k * 0.022), (0.022, 0.004, 0.0035), SEAM, nu=8, nv=6)

# toalla doblada sobre el antebrazo
start, end = V((0.345, -0.005, 0.762)), V((0.165, -0.185, 0.755))
along = (end - start).normalized()
out = V((-along.y, along.x, 0)).normalized()
if out.y > 0:
    out = -out
for layer, (s0, s1, zf, zb, rad) in enumerate([(0.00, 0.90, 0.505, 0.55, 0.062), (0.42, 0.78, 0.475, 0.53, 0.065)]):
    cols = []
    for i in range(13):
        u = i / 12
        c = start.lerp(end, s0 + (s1 - s0) * u)
        wav = 0.006 * math.sin(u * 13 + layer)
        prof = [(1.00 + 0.0, zf), (1.04, zf + 0.09), (1.0, c.z - 0.09), (1.0, c.z)]
        line = [c + out * (rad * k + wav) + V((0, 0, z - c.z)) for k, z in prof]
        line += [c + out * rad * math.cos(a) + V((0, 0, rad * math.sin(a)))
                 for a in [math.pi * j / 8 for j in range(1, 8)]]
        line += [c - out * (rad - wav) + V((0, 0, z - c.z)) for z in (c.z, c.z - 0.09, zb)]
        cols.append(line)
    grid(cols, TOWEL, solid=0.008, subdiv=1)


# ---------------------------------------------------------------- ensamblado
def finish(name):
    """Aplica modificadores, asegura color blanco y une las piezas."""
    parts = GROUPS[name]
    bpy.ops.object.select_all(action="DESELECT")
    for o in parts:
        o.select_set(True)
    bpy.context.view_layer.objects.active = parts[0]
    if any(o.modifiers for o in parts):
        bpy.ops.object.convert(target="MESH")
    for o in parts:
        if "Col" not in o.data.color_attributes:
            c = o.data.color_attributes.new("Col", "FLOAT_COLOR", "POINT")
            for d in c.data:
                d.color = (1, 1, 1, 1)
    bpy.ops.object.join()
    o = bpy.context.view_layer.objects.active
    o.name = o.data.name = name
    return o


cuerpo = finish("Cuerpo")
cabeza = finish("Cabeza")
for o in GROUPS["Bigote"]:          # Subdivision aplicada ANTES de los shape keys
    md = o.modifiers.new("sub", "SUBSURF")
    md.levels = md.render_levels = 1
bigote = finish("Bigote")

# normalizar: suelas en Z=0 y altura total 1.70
every = (cuerpo, cabeza, bigote)
zs = [v.co.z for o in every for v in o.data.vertices]
K = 1.70 / (max(zs) - min(zs))
FIX = Matrix.Scale(K, 4) @ Matrix.Translation((0, 0, -min(zs)))
for o in every:
    o.data.transform(FIX)
    bm = bmesh.new()
    bm.from_mesh(o.data)
    for f in bm.faces:
        f.smooth = True
    for e in bm.edges:              # aristas duras solo en ángulos fuertes
        e.smooth = not (len(e.link_faces) == 2 and e.calc_face_angle(0) > math.radians(55))
    bm.to_mesh(o.data)
    bm.free()
    if hasattr(o.data, "use_auto_smooth"):      # Blender 3.6 / 4.0
        o.data.use_auto_smooth = True
        o.data.auto_smooth_angle = math.radians(55)

# pivotes y jerarquía
P_HEAD = FIX @ V((0, 0, 1.072))
tache = [v.co for v in bigote.data.vertices]
P_TACHE = V((0, sum(c.y for c in tache if abs(c.x) < 0.02) / max(1, sum(abs(c.x) < 0.02 for c in tache)),
             max(c.z for c in tache if abs(c.x) < 0.02)))
cabeza.data.transform(Matrix.Translation(-P_HEAD))
bigote.data.transform(Matrix.Translation(-P_TACHE))
cabeza.parent = cuerpo
cabeza.location = P_HEAD
bigote.parent = cabeza
bigote.location = P_TACHE - P_HEAD

# shape key de voz
bigote.shape_key_add(name="Basis", from_mix=False)
talk = bigote.shape_key_add(name="hablar", from_mix=False)
half = max(abs(v.co.x) for v in bigote.data.vertices)
for i, v in enumerate(bigote.data.vertices):
    t = min(abs(v.co.x) / half, 1.0)
    side = 1 if v.co.x > 0 else -1
    talk.data[i].co = v.co + V((side * 0.008 * t, -0.008 * t, 0.024 * t ** 1.4))
talk.value = 0.0

tris = sum(len(p.vertices) - 2 for o in every for p in o.data.polygons)
bpy.ops.export_scene.gltf(filepath=OUT, export_format="GLB", export_yup=True, export_morph=True)
print(f"OK -> {OUT} | triángulos: {tris} | objetos: {[o.name for o in every]}")
