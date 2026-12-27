//! Core engine of the **Anything** desktop search application.
//!
//! The crate is UI-agnostic: the GUI and the command line tool are thin
//! layers over [`Engine`](engine::Engine).

pub mod checked;
pub mod cloud;
pub mod cloudfolders;
pub mod config;
pub mod content;
pub mod engine;
pub mod extract;
pub mod filetypes;
pub mod filters;
pub mod fuzzy;
pub mod indexdir;
pub mod logging;
pub mod matcher;
pub mod ntfs;
pub mod ocr;
pub mod pageview;
pub mod place;
pub mod preview_data;
pub mod query;
pub mod search;
pub mod table;
pub mod text;
pub mod textmatch;
pub mod tokenizer;
pub mod usage;
pub mod walk;
pub mod watch;
pub mod worker;
