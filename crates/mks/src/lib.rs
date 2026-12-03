//! MKS remote console protocol client over WebSocket.

pub mod client;
pub mod consts;
pub mod cursor;
pub mod decode;
pub mod frame;
pub mod proxy;
pub mod tls;

pub use client::{
    spawn, spawn_with_options, AudioChunk, ClientError, Command, ConnectOptions, Event, Session,
    SharedFramebuffer,
};
pub use decode::Framebuffer;
pub use tls::TlsPolicy;
