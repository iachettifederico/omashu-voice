{ package }:
{ config, lib, ... }:

let
  cfg = config.programs.omashu-voice;
in
{
  options.programs.omashu-voice = {
    enable = lib.mkEnableOption "Omashu Voice virtual microphone with voice effects";

    package = lib.mkOption {
      type = lib.types.package;
      default = package;
      description = "The omashu-voice package to install.";
    };
  };

  config = lib.mkIf cfg.enable {
    # The virtual microphone is a PipeWire node; no kernel module is needed.
    assertions = [
      {
        assertion = config.services.pipewire.enable;
        message = "programs.omashu-voice needs PipeWire: set services.pipewire.enable = true.";
      }
    ];
    environment.systemPackages = [ cfg.package ];
  };
}
