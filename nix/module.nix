{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.programs.denial;
in
{
  options.programs.denial = {
    enable = lib.mkEnableOption "Denial, a Flutter-native Wayland compositor";
    package = lib.mkPackageOption pkgs "denial" { };

    engine.buildFromSource = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Build the locked release engine with the host's package set instead of
        reusing the pinned cache producer. Older libc or compiler runtimes
        automatically use this path. A cache miss otherwise builds the pinned
        producer from source without requiring this option.
      '';
    };

    plugins = {
      enable = lib.mkEnableOption "Denial's plugin development and composition tools";
      package = lib.mkPackageOption pkgs "denialPluginManager" { };
    };

    polkitAgent = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Whether to run a PolicyKit authentication agent in Denial sessions.
          Disable this when another desktop component already provides one.
        '';
      };
      command = lib.mkOption {
        type = lib.types.str;
        default = "${cfg.package}/bin/denial-polkit-agent";
        defaultText = lib.literalExpression ''
          "''${config.programs.denial.package}/bin/denial-polkit-agent"
        '';
        description = "Absolute command used for the PolicyKit authentication agent.";
      };
    };

    mobile.enable = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Whether Denial sessions run the mobile shell, for phones and tablets,
        instead of the desktop one. This sets up Denial alone: starting the
        session, the modem and the sensors are left to the system.
      '';
    };

    ddc.enable = lib.mkOption {
      type = lib.types.bool;
      default = !cfg.mobile.enable;
      defaultText = lib.literalExpression "!config.programs.denial.mobile.enable";
      description = ''
        Whether to enable I2C device access for Denial's DDC monitor controls.
        The access is to every I2C bus. On a phone those can lead to the
        charger and the touchscreen, so the mobile shell turns it off unless
        set here.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    nixpkgs.overlays = lib.mkAfter (
      lib.optional cfg.engine.buildFromSource (
        final: _prev: { denialFlutter = final.denialFlutterSource; }
      )
    );
    environment.systemPackages = [
      cfg.package
    ]
    ++ lib.optional cfg.plugins.enable cfg.plugins.package;
    fonts.packages = [ pkgs.source-han-sans ];
    # For denial-session; /etc/denial/session.conf still overrides it.
    environment.sessionVariables = lib.mkIf cfg.mobile.enable {
      DENIAL_SHELL_PROFILE = "mobile";
    };

    services.displayManager.sessionPackages = [ cfg.package ];
    services.graphical-desktop.enable = true;

    security.polkit.enable = true;
    security.rtkit.enable = true;
    hardware.i2c.enable = lib.mkDefault cfg.ddc.enable;
    programs.dconf.enable = lib.mkDefault true;
    programs.xwayland.enable = lib.mkDefault true;

    systemd.user.services.denial-polkit-agent = {
      enable = cfg.polkitAgent.enable;
      description = "PolicyKit authentication agent for Denial";
      documentation = [ "https://github.com/denialwm/denial" ];
      wantedBy = [ "denial-session.target" ];
      partOf = [ "denial-session.target" ];
      after = [ "graphical-session-pre.target" ];
      serviceConfig = {
        # This becomes a drop-in for the packaged unit. Clear its command
        # before applying the configurable one; simple services allow only one.
        ExecStart = [
          ""
          cfg.polkitAgent.command
        ];
        Restart = "on-failure";
        RestartSec = "250ms";
      };
    };

    services.dbus.packages = [ cfg.package ];
    systemd.packages = [ cfg.package ];
    environment.etc."systemd/system-sleep/denial-suspend-mode".source =
      "${cfg.package}/lib/systemd/system-sleep/denial-suspend-mode";

    xdg.portal = {
      enable = lib.mkDefault true;
      wlr = {
        enable = true;
        settings.screencast = {
          # Denial's portal chooses, with its own picker, in place of the
          # default slurp. Keep this absolute: the wlr portal does not
          # inherit the interactive session's PATH on NixOS.
          chooser_type = "dmenu";
          chooser_cmd = "${cfg.package}/bin/denial-portal --choose-source";
        };
      };
      extraPortals = [
        cfg.package
        pkgs.xdg-desktop-portal-gtk
      ];
      config.denial = {
        default = [ "gtk" ];
        "org.freedesktop.impl.portal.Settings" = [
          "denial"
          "gtk"
        ];
        "org.freedesktop.impl.portal.Access" = [
          "denial"
          "gtk"
        ];
        "org.freedesktop.impl.portal.AppChooser" = [
          "denial"
          "gtk"
        ];
        "org.freedesktop.impl.portal.FileChooser" = [
          "denial"
          "gtk"
        ];
        "org.freedesktop.impl.portal.RemoteDesktop" = "denial";
        "org.freedesktop.impl.portal.Inhibit" = "denial";
        "org.freedesktop.impl.portal.ScreenCast" = "denial";
        "org.freedesktop.impl.portal.Screenshot" = "wlr";
        # Passwords of sandboxed apps: oo7, else whichever keyring is there.
        "org.freedesktop.impl.portal.Secret" = [
          "oo7-portal"
          "*"
        ];
      };
    };
  };
}
