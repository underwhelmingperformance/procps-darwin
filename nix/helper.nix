# SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
#
# SPDX-License-Identifier: GPL-3.0-or-later
{
  inputs,
  lib,
  self,
  ...
}: let
  label = "io.github.underwhelmingperformance.procps-helperd";
  plistName = "${label}.plist";
  log = "/var/log/procps-helperd.log";
  newsyslog = ../packaging/newsyslog/procps-helperd.conf;

  # The launchd job, apart from the program arguments, which differ between
  # the nix-darwin module's job and the standalone job.
  serviceConfig = {
    Label = label;
    Sockets.Listeners = {
      SockPathName = "/var/run/procps-helperd.sock";
      SockPathMode = 438; # 0666
      SockType = "stream";
    };
    StandardErrorPath = log;
  };

  standalone =
    serviceConfig
    // {
      ProgramArguments = ["/usr/local/libexec/procps-helperd"];
    };
in {
  flake.darwinModules.default = {
    config,
    pkgs,
    ...
  }: let
    cfg = config.services.procps-helperd;
    inherit (config.programs.procps-darwin) layout;
    packages = self.packages.${pkgs.stdenv.hostPlatform.system};
  in {
    options.programs.procps-darwin.layout = lib.mkOption {
      type = lib.types.enum ["disabled" "suffixed" "plain"];
      default = "disabled";
      description = ''
        Install no tools, install ps-ng, top-ng, pgrep-ng and pkill-ng, or
        install the plain names that can take precedence over Apple's tools
        in PATH. This does not enable the helper service.
      '';
    };

    options.services.procps-helperd = {
      enable = lib.mkEnableOption ''
        procps-helperd, which reads other users' process data for the procps
        tools
      '';

      package = lib.mkOption {
        type = lib.types.package;
        inherit (packages) default;
        defaultText = lib.literalExpression "procps-darwin.packages.\${system}.default";
        description = "The package that contains procps-helperd.";
      };
    };

    config = lib.mkMerge [
      (lib.mkIf (layout != "disabled") {
        environment.systemPackages = [
          (
            if layout == "plain"
            then packages.plain
            else packages.default
          )
        ];
      })
      (lib.mkIf cfg.enable {
        launchd.daemons.procps-helperd = {
          command = lib.getExe' cfg.package "procps-helperd";
          inherit serviceConfig;
        };

        environment.etc."newsyslog.d/procps-helperd.conf".source = newsyslog;

        # The log can record which users ran the tools and when. launchd would
        # create it with mode 0644, so create it first, readable only by root and
        # admin.
        system.activationScripts.extraActivation.text = ''
          touch ${log}
          chown root:admin ${log}
          chmod 640 ${log}
        '';
      })
    ];
  };

  perSystem = {
    config,
    pkgs,
    system,
    ...
  }: let
    evaluate = settings:
      (inputs.nix-darwin.lib.darwinSystem {
        modules = [
          self.darwinModules.default
          {
            nixpkgs.pkgs = pkgs;
            nixpkgs.hostPlatform = system;
            system.stateVersion = 6;
          }
          settings
        ];
      }).config;

    darwin = evaluate {services.procps-helperd.enable = true;};

    checkLayout = layout: helper: let
      evaluated = evaluate (
        lib.optionalAttrs (layout != null) {programs.procps-darwin.layout = layout;}
        // lib.optionalAttrs helper {services.procps-helperd.enable = true;}
      );
      installed = package: lib.any (p: p.name == package.name && p.outPath == package.outPath) evaluated.environment.systemPackages;
    in
      assert installed config.packages.default == (layout == "suffixed");
      assert installed config.packages.plain == (layout == "plain");
      assert (evaluated.environment.launchDaemons ? ${plistName}) == helper;
      assert (evaluated.environment.etc ? "newsyslog.d/procps-helperd.conf") == helper; true;

    python = pkgs.python3.interpreter;
  in {
    packages.helper-plist =
      pkgs.writeText plistName (lib.generators.toPlist {escape = true;} standalone + "\n");

    checks = {
      helper-plist = pkgs.runCommand "helper-plist" {} ''
        diff -u ${config.packages.helper-plist} ${../packaging/launchd + "/${plistName}"}
        touch $out
      '';

      tools-module = assert lib.all (layout: lib.all (checkLayout layout) [false true]) ["suffixed" "plain" "disabled" null];
        pkgs.runCommand "tools-module" {} "touch $out";

      # nix-darwin runs the module's command through
      # `/bin/sh -c '/bin/wait4path /nix/store && exec …'`, so the program
      # arguments of the module's job differ from the standalone job's.
      helper-module = pkgs.runCommand "helper-module" {} ''
        ${python} ${./helper-module.py} \
          ${config.packages.helper-plist} \
          ${pkgs.writeText plistName darwin.environment.launchDaemons.${plistName}.text} \
          ${lib.getExe' config.packages.default "procps-helperd"}
        diff -u ${newsyslog} ${darwin.environment.etc."newsyslog.d/procps-helperd.conf".source}
        grep -F 'chmod 640 ${log}' ${pkgs.writeText "activation" darwin.system.activationScripts.extraActivation.text}
        touch $out
      '';
    };
  };
}
