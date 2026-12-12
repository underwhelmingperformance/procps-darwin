// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Controlled child for the integration tests.

fn main() -> std::process::ExitCode {
    procps_test_child::entry()
}
