# SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
#
# SPDX-License-Identifier: GPL-3.0-or-later
{
  config,
  lib,
  ...
}: let
  system = "aarch64-darwin";

  targets = path: root: derivations:
    lib.mapAttrsToList (name: drv: {
      inherit system;
      attr = ".#${path}.${name}";
      rootDrvPath = drv.drvPath;
      rootSuffix = "${system}/${root}-${name}";
      os = "macos-26";
      cohort = system;
    })
    derivations;
in {
  flake.cupboardOutputs =
    targets "packages.${system}" "packages" config.flake.packages.${system}
    ++ targets "legacyPackages.${system}.cargoArtifacts" "cargo-artifacts" config.flake.legacyPackages.${system}.cargoArtifacts;
}
