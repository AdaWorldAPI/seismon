#[cfg(feature = "dev-tools")]
mod dev;

#[cfg(not(target_family = "wasm"))]
use native::main;
#[cfg(target_family = "wasm")]
use web::main;

#[cfg(not(target_family = "wasm"))]
mod native;
#[cfg(target_family = "wasm")]
mod web;
