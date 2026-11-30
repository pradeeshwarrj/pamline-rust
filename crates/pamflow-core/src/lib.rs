//! pamflow-core: settings, project discovery and the job event protocol
//! shared by every part of the Rust engine.

pub mod audio_files;
pub mod audio_header;
pub mod collate;
pub mod config;
pub mod config_edit;
pub mod config_save;
pub mod events;
pub mod filter;
pub mod inspect;
pub mod project;
pub mod project_jobs;
pub mod process;
pub mod rcsv;
pub mod rframe;
pub mod rnum;
pub mod rtime;
pub mod scan;
pub mod stage_log;
pub mod standardize;
pub mod audio_read;
pub mod birdnet;
pub mod tflite;
pub mod rrng;
pub mod detect;
