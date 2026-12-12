# SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
#
# SPDX-License-Identifier: GPL-3.0-or-later
{
  self,
  lib,
  ...
}: {
  flake.overlays.default = _: prev: let
    inherit (prev.stdenv.hostPlatform) system;
    packages = self.packages.${system};
  in
    lib.optionalAttrs (self.packages ? ${system}) {
      procps-darwin = packages.default;
      procps-darwin-plain = packages.plain;
    };

  perSystem = {
    config,
    pkgs,
    system,
    ...
  }: let
    inherit (config.procps-darwin) craneLib releaseArgs cargoArtifacts tools;

    manuals = suffix:
      lib.concatMapStringsSep "\n" (tool: ''
        install -Dm644 ${../man}/${tool}.1 "$out/share/man/man1/${tool}${suffix}.1"
      '')
      tools;
  in {
    # The aliases must preserve argv[0] because it selects pgrep or pkill.
    packages.plain = craneLib.buildPackage (releaseArgs
      // {
        inherit cargoArtifacts;
        pname = "procps-darwin-plain";
        doCheck = false;
        postInstall = manuals "";
        meta = {
          description = "procps-ng's ps, top, pgrep and pkill for macOS";
          homepage = "https://github.com/underwhelmingperformance/procps-darwin";
          license = lib.licenses.gpl3Plus;
          platforms = lib.platforms.darwin;
        };
      });

    packages.default = let
      inherit (config.packages) plain;
    in
      pkgs.runCommand "procps-darwin-${plain.version}" {
        pname = "procps-darwin";
        inherit (plain) meta version;
      } ''
        ${manuals "-ng"}
        mkdir -p "$out/bin"
        for tool in ${lib.escapeShellArgs tools}; do
          ln -s "${plain}/bin/$tool" "$out/bin/$tool-ng"
        done
        ln -s ${plain}/bin/procps-helperd "$out/bin/procps-helperd"
      '';

    # launchd starts procps-helperd, so it has no app.
    apps = lib.genAttrs tools (tool: {
      type = "app";
      program = lib.getExe' config.packages.default "${tool}-ng";
      meta.description = "procps-ng's ${tool} for macOS";
    });

    checks.installation = let
      inherit (config.packages) default plain;
      apps = self.apps.${system};
      overlay = pkgs.extend self.overlays.default;
    in
      assert overlay.procps-darwin == default;
      assert overlay.procps-darwin-plain == plain;
      assert builtins.attrNames apps == lib.sort lib.lessThan tools;
      assert lib.all (tool: apps.${tool}.program == "${default}/bin/${tool}-ng") tools;
        pkgs.runCommand "installation" {} ''
          suffixed=${default}/bin
          plain=${plain}/bin
          for suffix in "" -ng; do
            if [[ -n $suffix ]]; then
              bin=$suffixed
              other=$plain
            else
              bin=$plain
              other=$suffixed
            fi
            printf '%s\n' "pgrep$suffix" "pkill$suffix" procps-helperd "ps$suffix" "top$suffix" > expected
            ls -1A "$bin" > actual
            diff -u expected actual
            test -x "$bin/procps-helperd"
            for tool in ${lib.escapeShellArgs tools}; do
              test -x "$bin/$tool$suffix"
              test -s "$bin/../share/man/man1/$tool$suffix.1" || test -s "$bin/../share/man/man1/$tool$suffix.1.gz"
              test "$(PATH=$bin:$other command -v "$tool")" = "$plain/$tool"
              test "$(PATH=$bin:$other command -v "$tool-ng")" = "$suffixed/$tool-ng"
            done
          done
          touch $out
        '';

    checks.installed-commands = pkgs.runCommand "installed-commands" {} ''
      export PATH=${config.packages.default}/bin:${config.packages.plain}/bin:$PATH
      for suffix in "" -ng; do
        for tool in ${lib.escapeShellArgs tools}; do
          name=$tool$suffix
          "$name" --version | grep -F "$name from procps-darwin "
          "$name" --help > "$name.help"
        done
        grep -F -- '-l, --list-name' "pgrep$suffix.help"
        grep -F -- '-e, --echo' "pkill$suffix.help"

        # Neither invocation has a target. The short options are tool-specific.
        status=0
        "pgrep$suffix" -e --help 2>error || status=$?
        test "$status" = 2
        grep -F "pgrep$suffix: invalid option -- 'e'" error
        status=0
        "pkill$suffix" -l --help 2>error || status=$?
        test "$status" = 2
        grep -F "pkill$suffix: invalid option -- 'l'" error
      done
      ps --info 2>plain
      ps-ng --info 2>suffixed
      diff -u plain suffixed
      sed 's/top-ng /top /g' top-ng.help | diff -u top.help -
      touch $out
    '';
  };
}
