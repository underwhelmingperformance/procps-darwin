// SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
// SPDX-FileCopyrightText: 2002-2026 Jim Warner <james.warner@comcast.net>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// Translated in part from procps-ng v4.0.8 src/top/top.c (`configs_path`
// and `configs_reads`) and src/top/top.h.

use std::{
    ffi::{OsStr, OsString},
    fs::{DirBuilder, File, Permissions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use darwin_proc::Uid;
use tempfile::NamedTempFile;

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
    /// The personal file for `W`, empty if no personal path was usable.
    pub(super) destination: PathBuf,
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
                source: path.clone(),
                destination: path,
            });
        }

        let destination = xdg_path(home.as_deref(), xdg, &name).unwrap_or_default();
        if !destination.as_os_str().is_empty()
            && let Some(bytes) = read(&destination)?
        {
            return Ok(Self {
                bytes: Some(bytes),
                source: destination.clone(),
                destination,
            });
        }
        let bytes = read(defaults)?;
        let source = if bytes.is_some() {
            defaults.to_owned()
        } else {
            PathBuf::new()
        };
        Ok(Self {
            bytes,
            source,
            destination,
        })
    }

    pub(super) fn save(&self, bytes: &[u8]) -> io::Result<()> {
        self.save_personal(bytes, Path::new(DEFAULTS))
    }

    fn save_personal(&self, bytes: &[u8], defaults: &Path) -> io::Result<()> {
        if bytes.len() as u64 > READ_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("configuration exceeds {READ_LIMIT} bytes"),
            ));
        }
        let directory = self
            .destination
            .parent()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::ENOENT))?;
        // Renaming replaces a final symlink, but follows a symlink at
        // `procps`. An invocation as `topdefault` could then replace the
        // system defaults themselves, even if the file does not yet exist.
        if let (Some(name), Some(system_name), Some(etc)) = (
            self.destination.file_name(),
            defaults.file_name(),
            defaults.parent(),
        ) && name.eq_ignore_ascii_case(system_name)
            && directory.canonicalize()? == etc.canonicalize()?
        {
            return Err(io::Error::from_raw_os_error(libc::EACCES));
        }
        let mut temporary = NamedTempFile::new_in(directory)?;
        temporary
            .as_file()
            .set_permissions(Permissions::from_mode(0o600))?;
        temporary.write_all(bytes)?;
        temporary.as_file().sync_all()?;
        temporary.persist(&self.destination)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs, io,
        os::unix::fs::{PermissionsExt, symlink},
        path::{Path, PathBuf},
    };

    use assert_matches::assert_matches;
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::{ConfigFile, READ_LIMIT};
    use crate::system::testing::FakeSystem;

    #[test]
    fn even_an_empty_legacy_file_takes_precedence_and_is_replaced_atomically() -> io::Result<()> {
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
        let original = home.path().join("original");
        let modern = home.path().join("procps/top-ngrc");
        fs::create_dir(home.path().join("procps"))?;
        fs::write(&modern, b"modern")?;
        fs::write(&legacy, b"")?;
        fs::hard_link(&legacy, &original)?;

        let file = ConfigFile::discover("/bin/top-ng".as_ref(), &system)?;
        assert_eq!(
            (&file.source, &file.destination, &file.bytes),
            (&legacy, &legacy, &Some(vec![]))
        );
        file.save(b"new")?;
        assert_eq!(fs::read(&original)?, b"");
        assert_eq!(fs::read(&legacy)?, b"new");
        assert_eq!(fs::metadata(&legacy)?.permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read(&modern)?, b"modern");
        assert_eq!(fs::read_dir(home.path())?.count(), 3);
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
        assert_eq!(
            (file.source, file.destination, file.bytes),
            (modern.clone(), modern, Some(vec![0xff]))
        );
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
        let personal = home.path().join(".config/procps/top-ngrc");

        let file = ConfigFile::discover_in(
            "top-ng".as_ref(),
            variable,
            variable,
            || Some(home.path().to_owned()),
            &defaults,
        )?;
        assert_eq!(
            (&file.source, &file.destination, &file.bytes),
            (&defaults, &personal, &Some(b"system".to_vec()))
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
        file.save(b"personal")?;
        assert_eq!(fs::read(&personal)?, b"personal");
        assert_eq!(fs::read(&defaults)?, b"system");
        Ok(())
    }

    #[test]
    fn xdg_without_a_home_or_defaults_still_gives_a_save_path() -> io::Result<()> {
        let xdg = tempfile::tempdir()?;
        let file = ConfigFile::discover_in(
            "alias".as_ref(),
            None,
            Some(xdg.path()),
            || None,
            &xdg.path().join("defaults"),
        )?;
        assert_eq!(
            (file.bytes, file.source, file.destination),
            (None, PathBuf::new(), xdg.path().join("procps/aliasrc"))
        );
        Ok(())
    }

    #[rstest]
    #[case::relative_passwd(None)]
    #[case::overlong_xdg(Some("x".repeat(1024)))]
    fn no_personal_path_never_writes_the_defaults(#[case] xdg: Option<String>) -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let defaults = directory.path().join("topdefaultrc");
        fs::write(&defaults, b"system")?;
        let file = ConfigFile::discover_in(
            "top".as_ref(),
            None,
            xdg.map(|name| directory.path().join(name)).as_deref(),
            || Some("relative".into()),
            &defaults,
        )?;
        assert_eq!(
            (&file.source, &file.destination),
            (&defaults, &PathBuf::new())
        );
        assert_matches!(file.save(b"new"), Err(error) if error.kind() == io::ErrorKind::NotFound);
        assert_eq!(fs::read(&defaults)?, b"system");
        Ok(())
    }

    #[test]
    fn a_directory_alias_cannot_make_the_defaults_a_personal_file() -> io::Result<()> {
        let etc = tempfile::tempdir()?;
        let defaults = etc.path().join("topdefaultrc");
        fs::write(&defaults, b"system")?;
        let xdg = tempfile::tempdir()?;
        symlink(etc.path(), xdg.path().join("procps"))?;
        let file = ConfigFile::discover_in(
            "topdefault".as_ref(),
            None,
            Some(xdg.path()),
            || None,
            &defaults,
        )?;
        assert_matches!(file.save_personal(b"new", &defaults), Err(error) if error.kind() == io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read(&defaults)?, b"system");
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

    #[test]
    fn a_save_cannot_replace_a_file_with_more_than_top_can_read() -> io::Result<()> {
        let home = tempfile::tempdir()?;
        let path = home.path().join(".toprc");
        fs::write(&path, b"original")?;
        let file = ConfigFile::discover_in(
            "top".as_ref(),
            Some(home.path()),
            None,
            || None,
            &home.path().join("defaults"),
        )?;
        let too_long = usize::try_from(READ_LIMIT).expect("small limit") + 1;
        assert_matches!(file.save(&vec![0; too_long]), Err(error) if error.kind() == io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&path)?, b"original");
        Ok(())
    }

    #[test]
    fn failed_replacement_leaves_the_old_entry_and_no_temporary_file() -> io::Result<()> {
        let home = tempfile::tempdir()?;
        let path = home.path().join(".toprc");
        fs::write(&path, b"original")?;
        let file = ConfigFile::discover_in(
            "top".as_ref(),
            Some(home.path()),
            None,
            || None,
            &home.path().join("defaults"),
        )?;
        fs::rename(&path, home.path().join("original"))?;
        fs::create_dir(&path)?;
        assert_matches!(file.save(b"replacement"), Err(_));
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(home.path())?.count(), 2);
        assert_eq!(fs::read(home.path().join("original"))?, b"original");
        Ok(())
    }
}
