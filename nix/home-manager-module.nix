# The Home Manager module: this computer's worker, `ensemble-worker serve`,
# for the person whose home it is, on Linux (a systemd user service) and on
# macOS (a launchd agent). It only runs the worker: its settings, keys and
# harnesses are made and changed with `ensemble-worker`, as on any platform.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkEnableOption mkIf;
  cfg = config.services.ensemble.worker;
  worker = import ./worker.nix { inherit self lib; };
  path = lib.makeBinPath ([ cfg.package pkgs.git ] ++ cfg.extraPackages);
  command = worker.command cfg;
in
{
  options.services.ensemble.worker = {
    enable = mkEnableOption ''
      this computer's Ensemble worker, `ensemble-worker serve`: it works on the
      tasks of its hub in the git repositories of its workspace
    '';
  }
  // worker.options { inherit pkgs; };

  config = mkIf cfg.enable {
    home.packages = [ cfg.package ];

    systemd.user.services.ensemble-worker = mkIf pkgs.stdenv.hostPlatform.isLinux {
      Unit.Description = "Ensemble worker";
      Service = {
        ExecStart = lib.escapeShellArgs command;
        Environment = [ "PATH=${path}" ];
        Restart = "on-failure";
      }
      // lib.optionalAttrs (cfg.environmentFile != null) {
        EnvironmentFile = cfg.environmentFile;
      };
      Install.WantedBy = [ "default.target" ];
    };

    launchd.agents.ensemble-worker = mkIf pkgs.stdenv.hostPlatform.isDarwin {
      enable = true;
      config = {
        ProgramArguments = [
          "/bin/sh"
          "-c"
          (worker.shellCommand cfg)
        ];
        EnvironmentVariables.PATH = "${path}:/usr/bin:/bin";
        KeepAlive = true;
        RunAtLoad = true;
        StandardErrorPath = "${config.home.homeDirectory}/Library/Logs/ensemble-worker.log";
      };
    };
  };
}
