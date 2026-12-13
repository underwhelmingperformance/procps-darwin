# SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
#
# SPDX-License-Identifier: GPL-3.0-or-later
{
  lib,
  withSystem,
  ...
}: {
  flake.apps.aarch64-linux.harness-generate = withSystem "aarch64-linux" ({
    config,
    pkgs,
    ...
  }: let
    inherit (config.procps-darwin) craneLib commonArgs;

    harnessArgs = commonArgs // {cargoExtraArgs = "--locked -p procps-harness";};

    harness = craneLib.buildPackage (harnessArgs
      // {
        cargoArtifacts = craneLib.buildDepsOnly (harnessArgs
          // {
            doCheck = false;
            buildPhaseCargoCommand = "cargoWithProfile build ${harnessArgs.cargoExtraArgs}";
          });
        doCheck = false;
        meta.mainProgram = "procps-harness";
      });

    procps = pkgs.procps.overrideAttrs (previous: {
      version = "4.0.8";
      src = pkgs.fetchurl {
        url = "mirror://sourceforge/procps-ng/procps-ng-4.0.8.tar.xz";
        hash = "sha256-qAmjcaVoo119gnq1hQYeDOo0Sylnw6+GTP09O6PC0LM=";
      };

      # nixpkgs builds top with its original look. The golden files record
      # procps-ng's own defaults.
      configureFlags = lib.remove "--disable-modern-top" previous.configureFlags;
    });

    generate = pkgs.writeShellApplication {
      name = "harness-generate";
      runtimeInputs = [harness pkgs.util-linux];
      text = ''
        # procps-ng pads pid columns to the number of digits in pid_max - 1.
        # macOS allocates pids up to 99999, so show procps-ng that limit.
        pid_max=$(mktemp)
        printf '100000\n' >"$pid_max"
        mount --bind "$pid_max" /proc/sys/kernel/pid_max

        # The tests on macOS run as an unprivileged user.
        exec procps-harness generate --tools ${procps}/bin --user 65534:65534 "$@"
      '';
    };
  in {
    type = "app";
    program = lib.getExe generate;
    meta.description = "Write the golden files from procps-ng ${procps.version}";
  });
}
