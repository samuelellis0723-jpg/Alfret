import { useEffect, useRef, useState } from 'react';
import * as THREE from 'three';
import { GLTFLoader } from 'three/examples/jsm/loaders/GLTFLoader.js';
import { resolveStageState } from './alfred-stage-state.js';

export { resolveStageState };

export const MAX_HEAD_YAW = (35 * Math.PI) / 180;
export const MAX_HEAD_PITCH = (20 * Math.PI) / 180;
export const CONFIRM_HEAD_ROLL = (8 * Math.PI) / 180;
export const THINKING_PULSE_HZ = 1.1;

const ALFRED_HEIGHT = 1.7;
const ALFRED_MID_Y = ALFRED_HEIGHT / 2;
const DEFAULT_MODEL_URL = '/models/alfred.glb';
const CAMERA_FOV_DEG = 34;
const VIEWPORT_MOBILE_BREAKPOINT = 768;

const EMISSIVE_COLORS = {
  idle: '#FFB85C',
  listening: '#4ADE80',
  thinking: '#F59E0B',
  confirm: '#EAB308',
  speaking: '#FFC872',
};

function clampNumber(value, min, max) {
  if (!Number.isFinite(value)) return 0;
  return Math.min(max, Math.max(min, value));
}

function damp(current, target, speed, dt) {
  return current + (target - current) * (1 - Math.exp(-speed * dt));
}

export function clampHeadRotation(yaw, pitch) {
  return {
    yaw: clampNumber(yaw, -MAX_HEAD_YAW, MAX_HEAD_YAW),
    pitch: clampNumber(pitch, -MAX_HEAD_PITCH, MAX_HEAD_PITCH),
  };
}

export function getEmissiveStyle(state = 'idle', timeSec = 0, reducedMotion = false) {
  const safeTime = Number.isFinite(timeSec) ? timeSec : 0;
  switch (state) {
    case 'listening':
      return {
        colorHex: EMISSIVE_COLORS.listening,
        emissiveIntensity: 2.4,
        headPitchOffset: reducedMotion ? 0 : 0.08,
        headRollOffset: 0,
        headYawOffset: 0,
      };
    case 'thinking': {
      const pulse = 0.5 + 0.5 * Math.sin(2 * Math.PI * THINKING_PULSE_HZ * safeTime);
      return {
        colorHex: EMISSIVE_COLORS.thinking,
        emissiveIntensity: reducedMotion ? 1.9 : 1.35 + pulse * 0.95,
        headPitchOffset: reducedMotion ? 0 : -0.04,
        headRollOffset: reducedMotion ? 0 : -0.05,
        headYawOffset: 0,
      };
    }
    case 'confirm':
      return {
        colorHex: EMISSIVE_COLORS.confirm,
        emissiveIntensity: 2.2,
        headPitchOffset: 0,
        headRollOffset: CONFIRM_HEAD_ROLL,
        headYawOffset: 0,
      };
    case 'speaking':
      return {
        colorHex: EMISSIVE_COLORS.speaking,
        emissiveIntensity: 2.1,
        headPitchOffset: 0,
        headRollOffset: 0,
        headYawOffset: 0,
      };
    case 'idle':
    default:
      return {
        colorHex: EMISSIVE_COLORS.idle,
        emissiveIntensity: 1.6,
        headPitchOffset: 0,
        headRollOffset: 0,
        headYawOffset: 0,
      };
  }
}

export function createFallbackAlfred() {
  const root = new THREE.Group();
  root.name = 'AlfredFallback';

  const cuerpo = new THREE.Group();
  cuerpo.name = 'Cuerpo';

  const coatMat = new THREE.MeshStandardMaterial({
    name: 'frac_negro',
    color: 0x1c1d20,
    roughness: 0.62,
    metalness: 0.05,
  });
  const shirtMat = new THREE.MeshStandardMaterial({
    name: 'camisa',
    color: 0xf2f2f0,
    roughness: 0.65,
  });
  const goldMat = new THREE.MeshStandardMaterial({
    name: 'oro',
    color: 0xb8934e,
    roughness: 0.32,
    metalness: 0.85,
  });
  const helmetMat = new THREE.MeshStandardMaterial({
    name: 'casco_blanco',
    color: 0xecedef,
    roughness: 0.28,
    metalness: 0.05,
  });
  const skinMat = new THREE.MeshStandardMaterial({
    name: 'piel',
    color: 0xebc68c,
    roughness: 0.55,
  });
  const hairMat = new THREE.MeshStandardMaterial({
    name: 'pelo_gris',
    color: 0xb9babe,
    roughness: 0.6,
  });
  const darkMat = new THREE.MeshStandardMaterial({
    name: 'montura',
    color: 0x181512,
    roughness: 0.35,
    metalness: 0.5,
  });
  const aroLuzMat = new THREE.MeshStandardMaterial({
    name: 'aro_luz',
    color: 0xffc872,
    emissive: new THREE.Color(EMISSIVE_COLORS.idle),
    emissiveIntensity: 1.6,
    roughness: 0.4,
    metalness: 0.1,
  });

  // Zapatos apoyados exactamente en y = 0
  const shoeGeo = new THREE.BoxGeometry(0.11, 0.07, 0.22);
  for (const side of [-1, 1]) {
    const shoe = new THREE.Mesh(shoeGeo, coatMat);
    shoe.position.set(side * 0.11, 0.035, 0.03);
    cuerpo.add(shoe);
  }

  // Piernas
  const legGeo = new THREE.CylinderGeometry(0.068, 0.062, 0.5, 14);
  for (const side of [-1, 1]) {
    const leg = new THREE.Mesh(legGeo, coatMat);
    leg.position.set(side * 0.1, 0.32, 0);
    cuerpo.add(leg);
  }

  // Torso y chaleco
  const torso = new THREE.Mesh(new THREE.CylinderGeometry(0.18, 0.19, 0.52, 18), coatMat);
  torso.position.set(0, 0.81, 0);
  cuerpo.add(torso);

  const shirtFront = new THREE.Mesh(new THREE.BoxGeometry(0.13, 0.24, 0.04), shirtMat);
  shirtFront.position.set(0, 0.94, 0.165);
  cuerpo.add(shirtFront);

  const bowLeft = new THREE.Mesh(new THREE.BoxGeometry(0.055, 0.035, 0.025), darkMat);
  bowLeft.position.set(-0.035, 1.02, 0.185);
  const bowRight = bowLeft.clone();
  bowRight.position.x = 0.035;
  cuerpo.add(bowLeft, bowRight);

  // Brazos
  const armGeo = new THREE.CylinderGeometry(0.048, 0.042, 0.44, 12);
  for (const side of [-1, 1]) {
    const arm = new THREE.Mesh(armGeo, coatMat);
    arm.position.set(side * 0.23, 0.78, 0);
    arm.rotation.z = side * -0.14;
    cuerpo.add(arm);

    const cuff = new THREE.Mesh(new THREE.CylinderGeometry(0.045, 0.045, 0.04, 12), shirtMat);
    cuff.position.set(side * 0.26, 0.56, 0);
    cuerpo.add(cuff);
  }

  // Cuello metálico
  const neck = new THREE.Mesh(new THREE.CylinderGeometry(0.068, 0.072, 0.08, 16), goldMat);
  neck.position.set(0, 1.09, 0);
  cuerpo.add(neck);

  // Cabeza
  const cabeza = new THREE.Group();
  cabeza.name = 'Cabeza';
  cabeza.position.set(0, 1.072, 0);

  const helmet = new THREE.Mesh(new THREE.SphereGeometry(0.295, 24, 18), helmetMat);
  helmet.position.set(0, 0.33, 0);
  cabeza.add(helmet);

  const face = new THREE.Mesh(new THREE.SphereGeometry(0.235, 20, 16), skinMat);
  face.scale.set(1.0, 0.86, 0.45);
  face.position.set(0, 0.31, 0.205);
  cabeza.add(face);

  // Ojos y gafas
  for (const side of [-1, 1]) {
    const eye = new THREE.Mesh(new THREE.SphereGeometry(0.036, 12, 10), darkMat);
    eye.position.set(side * 0.095, 0.33, 0.295);
    cabeza.add(eye);

    const frame = new THREE.Mesh(new THREE.TorusGeometry(0.062, 0.006, 8, 20), darkMat);
    frame.position.set(side * 0.095, 0.33, 0.31);
    cabeza.add(frame);

    const cup = new THREE.Mesh(new THREE.CylinderGeometry(0.115, 0.115, 0.055, 20), coatMat);
    cup.rotation.z = Math.PI / 2;
    cup.position.set(side * 0.295, 0.31, 0.01);
    cabeza.add(cup);

    const ring = new THREE.Mesh(new THREE.TorusGeometry(0.092, 0.011, 10, 24), aroLuzMat);
    ring.rotation.y = Math.PI / 2;
    ring.position.set(side * 0.326, 0.31, 0.01);
    cabeza.add(ring);
  }

  // Bigote con morph target 'hablar'
  const bigoteGeo = new THREE.BoxGeometry(0.24, 0.048, 0.036, 4, 1, 1);
  const posAttr = bigoteGeo.attributes.position;
  const talkPositions = new Float32Array(posAttr.array.length);
  for (let i = 0; i < posAttr.count; i += 1) {
    const x = posAttr.getX(i);
    const y = posAttr.getY(i);
    const z = posAttr.getZ(i);
    const tipFactor = Math.min(1, Math.abs(x) / 0.12);
    const side = x >= 0 ? 1 : -1;
    talkPositions[i * 3] = x + side * 0.008 * tipFactor;
    talkPositions[i * 3 + 1] = y + (y < 0 ? -0.022 : 0.012) * tipFactor;
    talkPositions[i * 3 + 2] = z + 0.008 * tipFactor;
  }
  const talkAttr = new THREE.Float32BufferAttribute(talkPositions, 3);
  talkAttr.name = 'hablar';
  bigoteGeo.morphAttributes.position = [talkAttr];

  const bigote = new THREE.Mesh(bigoteGeo, hairMat);
  bigote.name = 'Bigote';
  bigote.position.set(0, 0.22, 0.285);
  bigote.morphTargetDictionary = { hablar: 0 };
  bigote.morphTargetInfluences = [0];
  cabeza.add(bigote);

  cuerpo.add(cabeza);
  root.add(cuerpo);
  return root;
}

function hasWebGLGlobal() {
  return (
    typeof window !== 'undefined' &&
    Boolean(window.WebGL2RenderingContext || window.WebGLRenderingContext)
  );
}

function readReducedMotion() {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
    return false;
  }
  return window.matchMedia('(prefers-reduced-motion: reduce)').matches;
}

function createContactShadow() {
  const size = 128;
  const canvas = document.createElement('canvas');
  canvas.width = size;
  canvas.height = size;
  const ctx = canvas.getContext('2d');
  if (ctx) {
    const grad = ctx.createRadialGradient(
      size / 2,
      size / 2,
      size * 0.06,
      size / 2,
      size / 2,
      size * 0.48
    );
    grad.addColorStop(0, 'rgba(10, 6, 4, 0.56)');
    grad.addColorStop(0.55, 'rgba(10, 6, 4, 0.24)');
    grad.addColorStop(1, 'rgba(10, 6, 4, 0)');
    ctx.fillStyle = grad;
    ctx.fillRect(0, 0, size, size);
  }
  const texture = new THREE.CanvasTexture(canvas);
  texture.colorSpace = THREE.SRGBColorSpace;
  const geometry = new THREE.PlaneGeometry(0.92, 0.58);
  const material = new THREE.MeshBasicMaterial({
    map: texture,
    transparent: true,
    depthWrite: false,
  });
  const mesh = new THREE.Mesh(geometry, material);
  mesh.rotation.x = -Math.PI / 2;
  mesh.position.set(0, 0.002, 0.02);
  mesh.name = 'ContactShadow';
  return { mesh, texture, geometry, material };
}

function disposeObjectTree(root) {
  if (!root) return;
  const seenMaterials = new Set();
  const seenTextures = new Set();
  root.traverse((obj) => {
    if (obj.geometry && typeof obj.geometry.dispose === 'function') {
      obj.geometry.dispose();
    }
    if (!obj.material) return;
    const materials = Array.isArray(obj.material) ? obj.material : [obj.material];
    for (const mat of materials) {
      if (!mat || seenMaterials.has(mat)) continue;
      seenMaterials.add(mat);
      for (const value of Object.values(mat)) {
        if (value && value.isTexture && !seenTextures.has(value)) {
          seenTextures.add(value);
          value.dispose();
        }
      }
      if (typeof mat.dispose === 'function') {
        mat.dispose();
      }
    }
  });
}

function collectRigHandles(modelRoot) {
  const cuerpo = modelRoot.getObjectByName('Cuerpo') || modelRoot;
  const cabeza = cuerpo.getObjectByName('Cabeza') || modelRoot.getObjectByName('Cabeza') || null;
  const bigote =
    cabeza?.getObjectByName('Bigote') || modelRoot.getObjectByName('Bigote') || null;

  const morphTargets = [];
  if (bigote) {
    bigote.traverse((node) => {
      if (
        node.isMesh &&
        node.morphTargetDictionary &&
        typeof node.morphTargetDictionary.hablar === 'number' &&
        Array.isArray(node.morphTargetInfluences)
      ) {
        morphTargets.push({
          mesh: node,
          index: node.morphTargetDictionary.hablar,
        });
      }
    });
  }

  const aroMaterials = [];
  const seen = new Set();
  modelRoot.traverse((node) => {
    if (!node.isMesh || !node.material) return;
    const materials = Array.isArray(node.material) ? node.material : [node.material];
    for (const mat of materials) {
      if (mat && mat.name === 'aro_luz' && !seen.has(mat)) {
        seen.add(mat);
        aroMaterials.push(mat);
      }
    }
  });

  return {
    root: modelRoot,
    cuerpo,
    cabeza,
    bigote,
    morphTargets,
    aroMaterials,
    baseCuerpoY: cuerpo.position.y,
    baseCuerpoRotZ: cuerpo.rotation.z,
    baseCabezaRotX: cabeza ? cabeza.rotation.x : 0,
    baseCabezaRotY: cabeza ? cabeza.rotation.y : 0,
    baseCabezaRotZ: cabeza ? cabeza.rotation.z : 0,
  };
}

function computeCameraLayout(camera, width, height, isMobile, sheetMode = 'default') {
  const safeW = Math.max(1, width);
  const safeH = Math.max(1, height);
  const aspect = safeW / safeH;
  const tanHalf = Math.tan(((CAMERA_FOV_DEG * Math.PI) / 180) / 2);

  const mobileMinimized = isMobile && sheetMode === 'minimized';
  const heightFrac = isMobile ? (mobileMinimized ? 0.62 : 0.44) : 0.56;
  const visibleH = ALFRED_HEIGHT / heightFrac;
  const dist = visibleH / (2 * tanHalf);
  const visibleW = visibleH * aspect;

  const screenX = isMobile
    ? 0.5
    : safeW >= 980
      ? 0.635
      : Math.min(0.75, 0.635 + (980 - safeW) * 0.00045);

  const feetScreenY = isMobile ? (mobileMinimized ? 0.74 : 0.5) : 0.875;
  const midScreenY = feetScreenY - heightFrac / 2;

  const camX = -(screenX - 0.5) * visibleW;
  const targetY = ALFRED_MID_Y + (midScreenY - 0.5) * visibleH;
  const camY = targetY + (isMobile ? 0.14 : 0.22);

  camera.aspect = aspect;
  camera.position.set(camX, camY, dist);
  camera.lookAt(camX, targetY, 0);
  camera.updateProjectionMatrix();

  return {
    headScreenX: screenX,
    headScreenY: feetScreenY - heightFrac * 0.78,
  };
}

export default function AlfredStage3D({
  state = 'idle',
  getSpeechLevel,
  layout = 'desktop',
  sheetMode = 'default',
  modelUrl = DEFAULT_MODEL_URL,
}) {
  const containerRef = useRef(null);
  const [webglAvailable, setWebglAvailable] = useState(hasWebGLGlobal);

  const stateRef = useRef(state);
  const speechLevelRef = useRef(getSpeechLevel);
  const layoutRef = useRef(layout);
  const sheetModeRef = useRef(sheetMode);
  const triggerRenderRef = useRef(null);

  useEffect(() => {
    stateRef.current = state;
    triggerRenderRef.current?.();
  }, [state]);

  useEffect(() => {
    speechLevelRef.current = getSpeechLevel;
  }, [getSpeechLevel]);

  useEffect(() => {
    layoutRef.current = layout;
    triggerRenderRef.current?.('resize');
  }, [layout]);

  useEffect(() => {
    sheetModeRef.current = sheetMode;
    triggerRenderRef.current?.('resize');
  }, [sheetMode]);

  useEffect(() => {
    if (!webglAvailable) return undefined;
    const container = containerRef.current;
    if (!container) return undefined;

    const canvas = document.createElement('canvas');
    canvas.className = 'alfred-stage-canvas';
    container.appendChild(canvas);

    let renderer;
    try {
      renderer = new THREE.WebGLRenderer({
        canvas,
        alpha: true,
        antialias: true,
        powerPreference: 'low-power',
      });
    } catch {
      canvas.remove();
      setWebglAvailable(false);
      return undefined;
    }

    renderer.toneMapping = THREE.ACESFilmicToneMapping;
    renderer.toneMappingExposure = 1.0;
    renderer.outputColorSpace = THREE.SRGBColorSpace;
    renderer.setClearColor(0x000000, 0);

    const scene = new THREE.Scene();
    const camera = new THREE.PerspectiveCamera(CAMERA_FOV_DEG, 1, 0.1, 30);

    // Iluminación local cálida inspirada en el estudio (sin HDRI ni CDN)
    const hemi = new THREE.HemisphereLight(0xffe7c2, 0x3b2114, 1.2);
    scene.add(hemi);

    const keyLight = new THREE.DirectionalLight(0xfff0d4, 2.25);
    keyLight.position.set(-2.2, 3.6, 3.4);
    scene.add(keyLight);

    const rimWarm = new THREE.DirectionalLight(0xffb56b, 0.95);
    rimWarm.position.set(2.8, 2.4, -2.0);
    scene.add(rimWarm);

    const rimCool = new THREE.DirectionalLight(0xd9e4ff, 0.45);
    rimCool.position.set(0.8, 2.2, -2.6);
    scene.add(rimCool);

    const contactShadow = createContactShadow();
    scene.add(contactShadow.mesh);

    let disposed = false;
    let contextLost = false;
    let rafId = 0;
    let lastFrameMs = performance.now();
    let elapsedSec = 0;
    let reducedMotion = readReducedMotion();

    let rig = null;
    let targetYaw = 0;
    let targetPitch = 0;
    let currentYaw = 0;
    let currentPitch = 0;
    let currentRoll = 0;
    let mouthLevel = 0;
    let screenAnchor = { headScreenX: 0.635, headScreenY: 0.44 };
    let containerRect = { left: 0, top: 0, width: 0, height: 0 };

    const targetColor = new THREE.Color(EMISSIVE_COLORS.idle);

    const isMobileEffective = () =>
      layoutRef.current === 'mobile' ||
      (typeof window !== 'undefined' &&
        window.innerWidth > 0 &&
        window.innerWidth <= VIEWPORT_MOBILE_BREAKPOINT);

    const updateSize = () => {
      if (disposed) return;
      const rect = container.getBoundingClientRect();
      containerRect = {
        left: rect.left,
        top: rect.top,
        width: rect.width,
        height: rect.height,
      };
      const width = Math.max(1, Math.round(rect.width || window.innerWidth || 1));
      const height = Math.max(1, Math.round(rect.height || window.innerHeight || 1));
      const mobile = isMobileEffective();
      const dpr = Math.min(window.devicePixelRatio || 1, mobile ? 1.5 : 2);
      renderer.setPixelRatio(dpr);
      renderer.setSize(width, height, false);
      screenAnchor = computeCameraLayout(camera, width, height, mobile, sheetModeRef.current);
    };

    const applyPose = (dt, instant = false) => {
      if (!rig) return;
      const activeState = stateRef.current;
      const style = getEmissiveStyle(activeState, elapsedSec, reducedMotion);
      targetColor.set(style.colorHex);

      for (const mat of rig.aroMaterials) {
        if (instant || reducedMotion) {
          mat.emissive.copy(targetColor);
          mat.emissiveIntensity = style.emissiveIntensity;
        } else {
          mat.emissive.lerp(targetColor, 1 - Math.exp(-9 * dt));
          const speed = activeState === 'thinking' ? 14 : 9;
          mat.emissiveIntensity = damp(mat.emissiveIntensity, style.emissiveIntensity, speed, dt);
        }
      }

      if (reducedMotion) {
        rig.cuerpo.position.y = rig.baseCuerpoY;
        rig.cuerpo.rotation.z = rig.baseCuerpoRotZ;
        if (rig.cabeza) {
          rig.cabeza.rotation.x = rig.baseCabezaRotX;
          rig.cabeza.rotation.y = rig.baseCabezaRotY;
          rig.cabeza.rotation.z = rig.baseCabezaRotZ + style.headRollOffset;
        }
        mouthLevel = 0;
        for (const item of rig.morphTargets) {
          item.mesh.morphTargetInfluences[item.index] = 0;
        }
        return;
      }

      // Respiración y balanceo sutiles en reposo
      const rawSpeech =
        activeState === 'speaking' && typeof speechLevelRef.current === 'function'
          ? Number(speechLevelRef.current())
          : 0;
      const safeSpeech = Number.isFinite(rawSpeech) ? clampNumber(rawSpeech, 0, 1) : 0;
      mouthLevel = damp(mouthLevel, safeSpeech, activeState === 'speaking' ? 22 : 12, dt);

      rig.cuerpo.position.y = rig.baseCuerpoY + Math.sin(elapsedSec * 1.45) * 0.0085 + mouthLevel * 0.003;
      rig.cuerpo.rotation.z = rig.baseCuerpoRotZ + Math.sin(elapsedSec * 0.72) * 0.011;

      const clampedLook = clampHeadRotation(
        targetYaw + style.headYawOffset,
        targetPitch + style.headPitchOffset
      );
      if (instant) {
        currentYaw = clampedLook.yaw;
        currentPitch = clampedLook.pitch;
        currentRoll = style.headRollOffset;
      } else {
        currentYaw = damp(currentYaw, clampedLook.yaw, 6.5, dt);
        currentPitch = damp(currentPitch, clampedLook.pitch, 6.5, dt);
        currentRoll = damp(currentRoll, style.headRollOffset, 5.5, dt);
      }

      if (rig.cabeza) {
        rig.cabeza.rotation.y = rig.baseCabezaRotY + currentYaw;
        rig.cabeza.rotation.x = rig.baseCabezaRotX + currentPitch;
        rig.cabeza.rotation.z = rig.baseCabezaRotZ + currentRoll;
      }

      for (const item of rig.morphTargets) {
        item.mesh.morphTargetInfluences[item.index] = mouthLevel;
      }
    };

    const renderFrame = (dt = 0.016, instant = false) => {
      if (disposed) return;
      applyPose(dt, instant);
      renderer.render(scene, camera);
    };

    const stopLoop = () => {
      if (rafId) {
        window.cancelAnimationFrame(rafId);
        rafId = 0;
      }
    };

    const tick = (nowMs) => {
      rafId = 0;
      if (disposed || document.hidden || reducedMotion) return;
      const dt = Math.min(0.05, Math.max(0.001, (nowMs - lastFrameMs) / 1000));
      lastFrameMs = nowMs;
      elapsedSec += dt;
      renderFrame(dt, false);
      rafId = window.requestAnimationFrame(tick);
    };

    const startLoop = () => {
      if (disposed || document.hidden || reducedMotion || rafId) return;
      lastFrameMs = performance.now();
      rafId = window.requestAnimationFrame(tick);
    };

    const attachModel = (modelRoot) => {
      if (disposed) {
        disposeObjectTree(modelRoot);
        return;
      }
      if (rig) {
        scene.remove(rig.root);
        disposeObjectTree(rig.root);
      }
      rig = collectRigHandles(modelRoot);
      scene.add(rig.root);
      if (!document.hidden) {
        renderFrame(0.016, true);
      }
      startLoop();
    };

    triggerRenderRef.current = (reason) => {
      if (disposed) return;
      if (reason === 'resize') {
        updateSize();
      }
      if (reducedMotion && !document.hidden) {
        renderFrame(0.016, true);
      }
    };

    updateSize();

    const loader = new GLTFLoader();
    loader.load(
      modelUrl,
      (gltf) => {
        attachModel(gltf.scene);
      },
      undefined,
      () => {
        if (!disposed) {
          attachModel(createFallbackAlfred());
        }
      }
    );

    const onPointerMove = (event) => {
      if (disposed || reducedMotion) return;
      const { left, top, width, height } = containerRect;
      if (!width || !height) return;
      const anchorX = left + width * screenAnchor.headScreenX;
      const anchorY = top + height * screenAnchor.headScreenY;
      const nx = clampNumber((event.clientX - anchorX) / Math.max(width * 0.5, 220), -1, 1);
      const ny = clampNumber((event.clientY - anchorY) / Math.max(height * 0.5, 220), -1, 1);
      const clamped = clampHeadRotation(nx * MAX_HEAD_YAW, ny * MAX_HEAD_PITCH);
      targetYaw = clamped.yaw;
      targetPitch = clamped.pitch;
    };

    const onPointerLeave = () => {
      targetYaw = 0;
      targetPitch = 0;
    };

    const onVisibilityChange = () => {
      if (document.hidden) {
        stopLoop();
      } else if (!reducedMotion) {
        startLoop();
      } else {
        renderFrame(0.016, true);
      }
    };

    const onContextLost = (event) => {
      event.preventDefault();
      contextLost = true;
      stopLoop();
      setWebglAvailable(false);
    };

    const motionMq =
      typeof window.matchMedia === 'function'
        ? window.matchMedia('(prefers-reduced-motion: reduce)')
        : null;

    const onMotionChange = (event) => {
      reducedMotion = event.matches;
      if (reducedMotion) {
        stopLoop();
        targetYaw = 0;
        targetPitch = 0;
        if (!document.hidden) {
          renderFrame(0.016, true);
        }
      } else if (!document.hidden) {
        renderFrame(0.016, true);
        startLoop();
      }
    };

    const handleResize = () => {
      updateSize();
      if (!document.hidden) {
        renderFrame(0.016, reducedMotion);
      }
    };

    const resizeObserver =
      typeof ResizeObserver === 'function' ? new ResizeObserver(handleResize) : null;
    if (resizeObserver) {
      resizeObserver.observe(container);
    } else {
      window.addEventListener('resize', handleResize);
    }

    window.addEventListener('pointermove', onPointerMove, { passive: true });
    window.addEventListener('blur', onPointerLeave);
    document.documentElement.addEventListener('pointerleave', onPointerLeave);
    document.addEventListener('visibilitychange', onVisibilityChange);
    canvas.addEventListener('webglcontextlost', onContextLost, false);
    if (motionMq) {
      if (typeof motionMq.addEventListener === 'function') {
        motionMq.addEventListener('change', onMotionChange);
      } else if (typeof motionMq.addListener === 'function') {
        motionMq.addListener(onMotionChange);
      }
    }

    return () => {
      disposed = true;
      triggerRenderRef.current = null;
      stopLoop();
      if (resizeObserver) {
        resizeObserver.disconnect();
      } else {
        window.removeEventListener('resize', handleResize);
      }
      window.removeEventListener('pointermove', onPointerMove);
      window.removeEventListener('blur', onPointerLeave);
      document.documentElement.removeEventListener('pointerleave', onPointerLeave);
      document.removeEventListener('visibilitychange', onVisibilityChange);
      canvas.removeEventListener('webglcontextlost', onContextLost, false);
      if (motionMq) {
        if (typeof motionMq.removeEventListener === 'function') {
          motionMq.removeEventListener('change', onMotionChange);
        } else if (typeof motionMq.removeListener === 'function') {
          motionMq.removeListener(onMotionChange);
        }
      }
      if (rig) {
        scene.remove(rig.root);
        disposeObjectTree(rig.root);
        rig = null;
      }
      scene.remove(contactShadow.mesh);
      contactShadow.geometry.dispose();
      contactShadow.material.dispose();
      contactShadow.texture.dispose();
      if (!contextLost && typeof renderer.forceContextLoss === 'function') {
        renderer.forceContextLoss();
      }
      renderer.dispose();
      canvas.remove();
    };
  }, [modelUrl, webglAvailable]);

  if (!webglAvailable) {
    return (
      <div
        className="alfred-stage-3d"
        data-stage-fallback="no-webgl"
        data-stage-state={state}
        aria-hidden="true"
      />
    );
  }

  return (
    <div
      ref={containerRef}
      className="alfred-stage-3d"
      data-stage-state={state}
      aria-hidden="true"
    />
  );
}
