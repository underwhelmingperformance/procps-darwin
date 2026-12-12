# SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
#
# SPDX-License-Identifier: GPL-3.0-or-later
{inputs, ...}: {
  perSystem = {
    config,
    lib,
    ...
  }: let
    inherit (config.procps-darwin) craneLib commonArgs checkArgs checkArtifacts testSrc;
    args =
      checkArgs
      // {
        cargoArtifacts = checkArtifacts;
        doInstallCargoArtifacts = false;
      };

    linuxArgs =
      checkArgs
      // {
        doInstallCargoArtifacts = false;
        pname = "procps-harness-linux";
        cargoExtraArgs = "--locked -p procps-harness --target aarch64-unknown-linux-gnu";
      };

    # The toolchain has no linker for Linux, so the dependencies are checked for
    # Linux, not built. Their build scripts and procedural macros still build
    # for Darwin. With `doCheck = false`, Crane's default check arguments leave
    # out `--all-targets`, which the dev-dependencies need.
    linuxArtifacts = craneLib.buildDepsOnly (linuxArgs
      // {
        cargoBuildCommand = "cargoWithProfile check";
        cargoCheckExtraArgs = "--all-targets";
        doCheck = false;
      });

    denyConfig = lib.fileset.toSource {
      root = ../.;
      fileset = ../deny.toml;
    };

    # Crane's manifest filter removes `license` and `publish`. cargo-deny needs
    # `license` for the workspace crates' licences, and `publish = false` to
    # allow their path dependencies under `allow-wildcard-paths`.
    denySrc = craneLib.mkDummySrc {
      inherit (commonArgs) src;
      cleanCargoTomlFilter = path:
        craneLib.filters.cargoTomlDefault path
        || lib.any (field: lib.take 2 path == field) [["package" "license"] ["package" "publish"]];
      extraDummyScript = "cp ${denyConfig}/deny.toml $out/deny.toml";
    };
  in {
    legacyPackages.cargoArtifacts = {
      release = config.procps-darwin.cargoArtifacts;
      checks = checkArtifacts;
      clippy-linux = linuxArtifacts;
    };

    checks = {
      build = config.packages.default;

      clippy = craneLib.cargoClippy (args
        // {
          cargoClippyExtraArgs = "--all-targets -- --deny warnings";
        });

      # The harness generates the golden files on Linux, where it compiles code
      # that the Darwin build leaves out.
      clippy-linux = craneLib.cargoClippy (linuxArgs
        // {
          cargoArtifacts = linuxArtifacts;
          cargoClippyExtraArgs = "--all-targets -- --deny warnings";
        });

      doc = craneLib.cargoDoc (args
        // {
          cargoDocExtraArgs = "--no-deps";
          env.RUSTDOCFLAGS = "--deny warnings";
        });

      # The pkill test's scenarios cannot apply their sandboxes in the build's
      # sandbox. They skip only when this variable is set, and fail otherwise.
      # When the pkill test's own sandbox is refused, the variable also lets the
      # test skip its check of the process table if its real group is nixbld.
      tests = craneLib.cargoTest (args
        // {
          src = testSrc;
          env.PROCPS_DARWIN_TEST_NIX_BUILD = "1";
        });

      deny = craneLib.cargoDeny (commonArgs
        // {
          inherit (craneLib.crateNameFromCargoToml {inherit (commonArgs) src;}) pname version;
          src = denySrc;
          # Crane vendors the dependencies from the source's lock file. Reading
          # it from the stub source would build that source during evaluation.
          cargoVendorDir = craneLib.vendorCargoDeps {inherit (commonArgs) src;};
          cargoExtraArgs = "";
          cargoDenyChecks = "bans licenses sources";
        });

      # A Nix build cannot fetch the advisory database, so this check reads the
      # pinned advisory-db input. `just audit` reads the live database.
      audit = craneLib.cargoAudit (commonArgs
        // {
          inherit (craneLib.crateNameFromCargoToml {inherit (commonArgs) src;}) pname version;
          inherit (inputs) advisory-db;
        });
    };
  };
}
