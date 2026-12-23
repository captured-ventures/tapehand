//! A small plugin for the tests of the plugin host, VST3 and CLAP: a gain with a look-ahead that
//! delays the sound and reports it, whose last parameter makes it misbehave once it gets sound.
//! Like many real ones it ignores parameter values that come in an empty block, glides from its
//! default to the values whenever it is activated, and puts out silence in its first block. Not
//! shipped.
//!
//! Three plugins are in it: `Tapeh Test Gain`, `Tapeh Test Mono` (the same, mono only) and `Tapeh
//! Test Synth` (no audio input).

#![allow(non_snake_case)]

mod clap;
mod dsp;
mod vst;
