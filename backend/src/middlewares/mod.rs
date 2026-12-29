pub mod auth;

pub use auth::{
    ensure_access_token, tailscale_auth_middleware, TailscaleAuth, ALFRED_ACCESS_TOKEN_KEY,
    ALFRED_TOKEN_HEADER,
};
