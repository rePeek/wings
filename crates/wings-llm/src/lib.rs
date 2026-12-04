#![doc = include_str!("../README.md")]

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
compile_error!("wings-llm currently supports only x86_64 Linux");

pub mod pi;
pub use pi::{
    Client, CloseReport, ConnectionState, Error, EventStream, LaunchOptions, PiRuntime,
    RuntimeState,
};
