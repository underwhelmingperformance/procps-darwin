// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated in part from procps-ng v4.0.8 src/top/top.c (`configs_path`
// and `configs_reads`) and src/top/top.h.

use std::{
    ffi::{OsStr, OsString},
    fs::{DirBuilder, File},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use darwin_proc::Uid;

use crate::system::System;

const DEFAULTS: &str = "/etc/topdefaultrc";

/// Size of procps-ng's `Rc_name`, including the terminating NUL.
const OURPATHSZ: usize = 1024;

/// A truncated read would lose settings on the next `W`.
const READ_LIMIT: u64 = 1024 * 1024;

#[derive(Debug, Default)]
pub(super) struct ConfigFile {
    /// `None` only if no file opened. Even an empty file must be parsed.
    pub(super) bytes: Option<Vec<u8>>,
    /// The path for diagnostics, empty if no file opened.
    pub(super) source: PathBuf,
}

/// Keep the exact spelling for diagnostics, including any double slash.
fn configs_path(directory: &Path, name: &OsStr) -> Option<PathBuf> {
    let mut path = directory.as_os_str().to_owned();
    path.push("/");
    path.push(name);
    (path.len() < OURPATHSZ).then(|| path.into())
}

fn xdg_path(home: Option<&Path>, xdg: Option<&Path>, name: &OsStr) -> Option<PathBuf> {
    let mut builder = DirBuilder::new();
    builder.mode(0o700);
    let fallback;
    let base = if let Some(path) = xdg.filter(|path| path.is_absolute()) {
        path
    } else {
        fallback = configs_path(home?, ".config".as_ref())?;
        let _ = builder.create(&fallback);
        &fallback
    };
    // As in configs_reads, only an open decides whether a file is usable.
    let directory = configs_path(base, "procps".as_ref())?;
    let _ = builder.create(&directory);
    configs_path(&directory, name)
}

/// Only an open failure lets discovery try another candidate. Don't block on
/// a named pipe in place of a configuration file.
fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let Ok(file) = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
    else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    let mut reader = file.take(READ_LIMIT + 1);
    reader
        .read_to_end(&mut bytes)
        .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))?;
    if reader.limit() == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{}: configuration exceeds {READ_LIMIT} bytes",
                path.display()
            ),
        ));
    }
    Ok(Some(bytes))
}

impl ConfigFile {
    pub(super) fn discover(program: &OsStr, system: &dyn System) -> io::Result<Self> {
        Self::discover_in(
            program,
            system.variable("HOME").as_deref().map(Path::new),
            system.variable("XDG_CONFIG_HOME").as_deref().map(Path::new),
            || {
                Uid::from(rustix::process::getuid().as_raw())
                    .home()
                    .ok()
                    .flatten()
            },
            Path::new(DEFAULTS),
        )
    }

    fn discover_in(
        program: &OsStr,
        home: Option<&Path>,
        xdg: Option<&Path>,
        passwd_home: impl FnOnce() -> Option<PathBuf>,
        defaults: &Path,
    ) -> io::Result<Self> {
        let home = home
            .filter(|path| path.is_absolute())
            .map(Path::to_owned)
            .or_else(|| passwd_home().filter(|path| path.is_absolute()));
        let mut name = crate::program_name(&[program.to_owned()], "top");
        name.push("rc");
        let mut legacy = OsString::from(".");
        legacy.push(&name);
        if let Some(path) = home.as_deref().and_then(|dir| configs_path(dir, &legacy))
            && let Some(bytes) = read(&path)?
        {
            return Ok(Self {
                bytes: Some(bytes),
                source: path,
            });
        }

        let destination = xdg_path(home.as_deref(), xdg, &name).unwrap_or_default();
        if !destination.as_os_str().is_empty()
            && let Some(bytes) = read(&destination)?
        {
            return Ok(Self {
                bytes: Some(bytes),
                source: destination,
            });
        }
        let bytes = read(defaults)?;
        let source = if bytes.is_some() {
            defaults.to_owned()
        } else {
            PathBuf::new()
        };
        Ok(Self { bytes, source })
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs, io,
        os::unix::fs::{PermissionsExt, symlink},
        path::Path,
    };

    use assert_matches::assert_matches;
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{ConfigFile, READ_LIMIT};
    use crate::system::testing::FakeSystem;

    #[test]
    fn even_an_empty_legacy_file_takes_precedence() -> io::Result<()> {
        let home = tempfile::tempdir()?;
        let path = home
            .path()
            .to_str()
            .expect("temporary path is UTF-8")
            .to_owned()
            .leak();
        let system = FakeSystem {
            variables: [("HOME", &*path), ("XDG_CONFIG_HOME", &*path)].into(),
            ..FakeSystem::default()
        };
        let legacy = home.path().join(".top-ngrc");
        let modern = home.path().join("procps/top-ngrc");
        fs::create_dir(home.path().join("procps"))?;
        fs::write(&modern, b"modern")?;
        fs::write(&legacy, b"")?;

        let file = ConfigFile::discover("/bin/top-ng".as_ref(), &system)?;
        assert_eq!((file.source, file.bytes), (legacy, Some(vec![])));
        Ok(())
    }

    #[test]
    fn a_legacy_open_error_falls_through_to_absolute_xdg() -> io::Result<()> {
        let home = tempfile::tempdir()?;
        let xdg = tempfile::tempdir()?;
        let modern = xdg.path().join("procps/toprc");
        symlink(".toprc", home.path().join(".toprc"))?;
        fs::create_dir(xdg.path().join("procps"))?;
        fs::write(&modern, b"\xff")?;

        let file = ConfigFile::discover_in(
            "top".as_ref(),
            Some(home.path()),
            Some(xdg.path()),
            || panic!("HOME is absolute"),
            &home.path().join("defaults"),
        )?;
        assert_eq!((file.source, file.bytes), (modern, Some(vec![0xff])));
        Ok(())
    }

    #[rstest]
    #[case::relative(Some(Path::new("relative")))]
    #[case::missing(None)]
    fn passwd_and_dot_config_supply_missing_or_relative_paths(
        #[case] variable: Option<&Path>,
    ) -> io::Result<()> {
        let home = tempfile::tempdir()?;
        let defaults = home.path().join("topdefaultrc");
        fs::write(&defaults, b"system")?;

        let file = ConfigFile::discover_in(
            "top-ng".as_ref(),
            variable,
            variable,
            || Some(home.path().to_owned()),
            &defaults,
        )?;
        assert_eq!(
            (file.source, file.bytes),
            (defaults, Some(b"system".to_vec()))
        );
        for directory in [".config", ".config/procps"] {
            assert_eq!(
                fs::metadata(home.path().join(directory))?
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }
        Ok(())
    }

    #[test]
    fn an_oversized_open_file_is_not_truncated_or_skipped() -> io::Result<()> {
        let home = tempfile::tempdir()?;
        fs::File::create(home.path().join(".toprc"))?.set_len(READ_LIMIT + 1)?;
        let result = ConfigFile::discover_in(
            "top".as_ref(),
            Some(home.path()),
            None,
            || None,
            &home.path().join("defaults"),
        );
        assert_matches!(result, Err(error) if error.kind() == io::ErrorKind::InvalidData);
        Ok(())
    }
}
