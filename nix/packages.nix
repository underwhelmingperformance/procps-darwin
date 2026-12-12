# SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
#
# SPDX-License-Identifier: GPL-3.0-or-later
_: {
  perSystem = {
    config,
    lib,
    ...
  }: let
    inherit (config.procps-darwin) craneLib releaseArgs cargoArtifacts tools;
  in {
    packages.default = craneLib.buildPackage (releaseArgs
      // {
        inherit cargoArtifacts;
        doCheck = false;
        meta = {
          description = "procps-ng's ps, top, pgrep and pkill for macOS";
          homepage = "https://github.com/underwhelmingperformance/procps-darwin";
          license = lib.licenses.gpl3Plus;
          platforms = lib.platforms.darwin;
        };
      });

    # launchd starts procps-helperd, so it has no app.
    apps = lib.genAttrs tools (tool: {
      type = "app";
      program = lib.getExe' config.packages.default tool;
      meta.description = "procps-ng's ${tool} for macOS";
    });
  };
}
