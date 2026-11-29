//! Cœur de VibeLauncher : tout ce que faisait `main.js` hors interface.
pub mod auth;
pub mod events;
pub mod fsutil;
pub mod http;
pub mod java;
pub mod launch;
pub mod loaders;
pub mod media;
pub mod paths;
pub mod rpc;
pub mod secure;
pub mod store;
pub use reqwest;
