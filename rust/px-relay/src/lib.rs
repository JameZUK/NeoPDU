//! Protocol between a Dominion PX controller and its relay-board PSoCs (RS-485, `/dev/ttyS1`).
//!
//! Reconstructed from Raritan's firmware 1.5.13 by static analysis, and checked on the wire.
//! This crate is pure protocol: no I/O, no allocation, so it runs the same on a desktop,
//! in tests, and on the ARMv4 target.
//!
//! Layers:
//! - [`check`]: CRC-16/CCITT-FALSE (register traffic) and the 8-bit sum (bootloader).
//! - [`frame`]: `A0 <stuffed addr payload check> A5` encoder and a streaming decoder.
//! - [`cmd`]: command `01` register read/write payloads and reply parsing.
//! - [`regs`]: the sw-PSoC register map and the outlet control bits.
//! - [`topo`]: which PSoC address and local index drive which outlet, per model.
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(test)]
extern crate std;

pub mod check;
pub mod cmd;
pub mod frame;
pub mod regs;
pub mod topo;
