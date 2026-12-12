// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Controlled child for the integration tests.

fn main() -> std::io::Result<()> {
    procps_test_child::run()
}
