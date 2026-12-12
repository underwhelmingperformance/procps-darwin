# SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
#
# SPDX-License-Identifier: GPL-3.0-or-later
{
  inputs,
  lib,
  flake-parts-lib,
  ...
}: {
  options.perSystem = flake-parts-lib.mkPerSystemOption (_: let
    t = lib.types;
  in {
    options.procps-darwin = {
      rustToolchain = lib.mkOption {
        type = t.package;
        description = "Rust toolchain for building";
      };

      rustfmtNightly = lib.mkOption {
        type = t.package;
        description = "Nightly rustfmt for unstable options";
      };

      rustfmtBin = lib.mkOption {
        type = t.str;
        description = "Path to nightly rustfmt binary";
      };

      craneLib = lib.mkOption {
        type = t.raw;
        description = "Crane library configured with the toolchain";
      };

      commonArgs = lib.mkOption {
        type = t.attrsOf t.raw;
        description = "Shared Crane build arguments";
      };

      tools = lib.mkOption {
        type = t.listOf t.str;
        description = "The tools that the package installs, each with a flake app";
      };

      programs = lib.mkOption {
        type = t.listOf t.str;
        description = "Every binary that the package installs";
      };

      releaseArgs = lib.mkOption {
        type = t.attrsOf t.raw;
        description = "Crane build arguments for the release package";
      };

      cargoArtifacts = lib.mkOption {
        type = t.package;
        description = "Pre-built Cargo dependencies for the release package";
      };

      testSrc = lib.mkOption {
        type = t.raw;
        description = "Source for the tests, which also has the golden files and the scenarios";
      };

      checkArgs = lib.mkOption {
        type = t.attrsOf t.raw;
        description = "Crane build arguments for the checks";
      };

      checkArtifacts = lib.mkOption {
        type = t.package;
        description = "Pre-built Cargo dependencies for the checks";
      };

      wrapscallion = lib.mkOption {
        type = t.package;
        description = "Commit message linter";
      };

      devShellDigest = lib.mkOption {
        type = t.package;
        description = "Program that prints a digest of the files that define the development shell";
      };
    };
  });

  config.perSystem = {
    config,
    pkgs,
    system,
    ...
  }: let
    fenixPkgs = inputs.fenix.packages.${system};
    rustfmtNightly = fenixPkgs.latest.rustfmt;

    # On aarch64-darwin, the toolchain also has the standard library for aarch64
    # Linux, so that clippy can check the harness code that only Linux compiles.
    rustToolchain = fenixPkgs.combine ([
        (fenixPkgs.stable.withComponents [
          "cargo"
          "clippy"
          "rust-src"
          "rust-analyzer"
          "rustc"
        ])
      ]
      ++ lib.optional (system == "aarch64-darwin")
      fenixPkgs.targets.aarch64-unknown-linux-gnu.stable.rust-std);

    craneLib = (inputs.crane.mkLib pkgs).overrideToolchain rustToolchain;

    tools = ["ps" "top" "pgrep" "pkill"];

    # Crane installs every binary that Cargo builds.
    programs = tools ++ ["procps-helperd"];

    root = ../.;

    # darwin-proc's build script compiles C files, which Crane's file sets
    # leave out.
    sourceFiles = lib.fileset.unions [
      (craneLib.fileset.cargoTomlAndLock root)
      (craneLib.fileset.rust root)
      (lib.fileset.fileFilter (file: file.hasExt "c" || file.hasExt "h") root)
      (root + "/clippy.toml")
    ];

    # The tests read the golden files and the scenarios through
    # `CARGO_MANIFEST_DIR`, and the licence test reads `REUSE.toml`. Neither
    # the build nor clippy reads them.
    testFiles = lib.fileset.unions [
      sourceFiles
      (root + "/REUSE.toml")
      (root + "/crates/procps-harness/golden")
      (root + "/crates/procps-harness/scenarios")
    ];
  in {
    procps-darwin = {
      inherit craneLib programs rustfmtNightly rustToolchain tools;

      commonArgs = {
        src = lib.fileset.toSource {
          inherit root;
          fileset = sourceFiles;
        };
        strictDeps = true;
        cargoExtraArgs = "--locked --workspace";

        # The cc crate passes `--target=arm64-apple-macosx`. The Nix compiler
        # wrapper warns about any target other than `arm64-apple-darwin`,
        # although LLVM reads both names as this platform.
        NIX_CC_WRAPPER_SUPPRESS_TARGET_WARNING = 1;
      };

      releaseArgs =
        config.procps-darwin.commonArgs
        // {
          cargoExtraArgs = lib.concatStringsSep " " (["--locked"] ++ map (program: "--bin ${program}") programs);
        };

      cargoArtifacts = craneLib.buildDepsOnly (config.procps-darwin.releaseArgs
        // {
          doCheck = false;
          buildPhaseCargoCommand = "cargoWithProfile build ${config.procps-darwin.releaseArgs.cargoExtraArgs}";
        });

      testSrc = lib.fileset.toSource {
        inherit root;
        fileset = testFiles;
      };

      # The checks build in the dev profile, as `cargo test` does, so the tests
      # run with debug assertions and overflow checks. Sharing the release
      # artifacts would turn both off.
      checkArgs = config.procps-darwin.commonArgs // {CARGO_PROFILE = "dev";};
      checkArtifacts = craneLib.buildDepsOnly config.procps-darwin.checkArgs;

      rustfmtBin = lib.getExe' rustfmtNightly "rustfmt";

      wrapscallion = pkgs.callPackage ./wrapscallion/package.nix {};

      devShellDigest = pkgs.writeShellApplication {
        name = "dev-shell-digest";
        runtimeInputs = [pkgs.coreutils pkgs.findutils pkgs.git];
        text = ''
          cd "$(git rev-parse --show-toplevel)"
          # Nix sees only the files that git tracks, so an untracked file such
          # as nix/.DS_Store must not change the digest.
          git ls-files -z flake.nix flake.lock nix |
            LC_ALL=C sort -z |
            while IFS= read -r -d "" file; do
              printf '%s\n' "$file"
              cat "$file"
              printf '\n'
            done |
            sha256sum |
            cut -d ' ' -f 1
        '';
      };
    };
  };
}
