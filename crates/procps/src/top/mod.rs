// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! `top`.

mod batch;
mod colour;
mod config;
mod config_file;
mod entry;
mod error;
mod field_editor;
mod fields;
mod filters;
mod frame;
mod getopt;
mod input;
mod inspection;
mod interactive;
mod number;
mod options;
mod parser;
mod process_action;
mod row;
mod sample;
mod screen;
mod summary;
mod terminfo;
mod text;
mod toggle;
mod window;
mod worker;

pub use entry::entry;
