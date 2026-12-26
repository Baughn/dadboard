{ config, lib, pkgs, ... }:

let
  cfg = config.services.dadboard;
in
{
  options.services.dadboard = {
    enable = lib.mkEnableOption "Dadboard server (family curation UI, signed UI bundles, Altibox ADB tunnel)";

    package = lib.mkOption {
      type = lib.types.package;
      description = "dadboard-server package (e.g. pkgs.callPackage <dadboard>/server { }).";
    };

    bind = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1:8787";
      description = "Address and port for dadboard-server HTTP/WS listener.";
    };

    adbTunnelPort = lib.mkOption {
      type = lib.types.port;
      default = 15555;
      description = "Loopback TCP port bridged over the tablet WebSocket to the Altibox TV box.";
    };

    environmentFile = lib.mkOption {
      type = lib.types.path;
      description = ''
        agenix secret env file containing:
          DADBOARD_TABLET_TOKEN=<64-hex-token>
          DADBOARD_DISCORD_WEBHOOK_URL=https://discord.com/api/webhooks/...
      '';
    };

    adbPrivateKeyFile = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      description = "agenix secret path for the dedicated Dadboard Altibox ADB private key (adbkey).";
    };

    adbPublicKeyFile = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      description = "Optional path for the matching adbkey.pub.";
    };

    bundleSigningKeyFile = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      description = "Optional agenix path to P-256 ECDSA bundle signing private key PEM (used with webAppDir to auto-seed v1 on first boot).";
    };

    webAppDir = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      description = "Optional path to web/app directory to auto-pack as signed v1 bundle if DB has no bundles yet.";
    };

    familyContacts = lib.mkOption {
      type = lib.types.str;
      default = "";
      description = "Semicolon-separated Name=Phone list shown on the board (e.g. 'Svein=+353 ...;Søster=+47 ...').";
    };

    agentTriggerDir = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Optional agent-bridge triggers spool directory (e.g. /var/lib/agent-bridge/dadboard/triggers) for waking Fixer on new Gmail IMAP arrivals.";
    };

    cloudflareTunnel = {
      enable = lib.mkEnableOption "Dashboard-managed Cloudflare Tunnel daemon (reads TUNNEL_TOKEN from tokenEnvFile)";
      tokenEnvFile = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        description = "agenix secret env file containing TUNNEL_TOKEN=<token-from-cloudflare-dashboard>.";
      };
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ];

    users.users.dadboard = {
      isSystemUser = true;
      group = "dadboard";
      home = "/var/lib/dadboard";
    };
    users.groups.dadboard = { };

    systemd.services.dadboard = {
      description = "Dadboard family dashboard and tablet ops server";
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      wantedBy = [ "multi-user.target" ];
      path = [ pkgs.android-tools pkgs.sqlite ];

      # Run preStart as root (+) so dadboard.env and dadboard-bundle-signing-key.pem
      # remain root:root 0400 (unreadable by the Fixer AI agent running as user `dadboard`).
      serviceConfig = {
        Type = "simple";
        User = "dadboard";
        Group = "dadboard";
        StateDirectory = "dadboard";
        StateDirectoryMode = "0750";
        EnvironmentFile = cfg.environmentFile;
        Environment = [
          "DADBOARD_BIND=${cfg.bind}"
          "DADBOARD_DB=/var/lib/dadboard/dadboard.sqlite"
          "DADBOARD_ADB_TUNNEL_PORT=${toString cfg.adbTunnelPort}"
          "DADBOARD_ADB_HOME=/var/lib/dadboard/adb-home"
          "DADBOARD_FAMILY_CONTACTS=${cfg.familyContacts}"
          "RUST_LOG=info,dadboard_server=info"
        ] ++ lib.optional (cfg.agentTriggerDir != null) "DADBOARD_AGENT_TRIGGER_DIR=${cfg.agentTriggerDir}";
        ExecStartPre = "+" + (pkgs.writeShellScript "dadboard-prestart" ''
          set -euo pipefail
          install -d -m 0750 -o dadboard -g dadboard /var/lib/dadboard
          ${lib.optionalString (cfg.adbPrivateKeyFile != null) ''
            install -d -m 0700 -o dadboard -g dadboard /var/lib/dadboard/adb-home /var/lib/dadboard/adb-home/.android
            install -m 0600 -o dadboard -g dadboard ${lib.escapeShellArg cfg.adbPrivateKeyFile} /var/lib/dadboard/adb-home/.android/adbkey
            ${lib.optionalString (cfg.adbPublicKeyFile != null) ''
              install -m 0644 -o dadboard -g dadboard ${lib.escapeShellArg cfg.adbPublicKeyFile} /var/lib/dadboard/adb-home/.android/adbkey.pub
            ''}
          ''}
          ${lib.optionalString (cfg.bundleSigningKeyFile != null && cfg.webAppDir != null) ''
            ${cfg.package}/bin/dadboard-server sync-bundle \
              ${lib.escapeShellArg cfg.webAppDir} \
              ${lib.escapeShellArg cfg.bundleSigningKeyFile} \
              /var/lib/dadboard/dadboard.sqlite \
              1
            chown dadboard:dadboard /var/lib/dadboard/dadboard.sqlite*
          ''}
        '');
        ExecStart = "${cfg.package}/bin/dadboard-server serve";
        Restart = "on-failure";
        RestartSec = "5s";

        # Systemd hardening
        ProtectSystem = "strict";
        ProtectHome = true;
        PrivateTmp = true;
        ProtectKernelTunables = true;
        ProtectControlGroups = true;
        RestrictSUIDSGID = true;
        LockPersonality = true;
        NoNewPrivileges = true;
      } // lib.optionalAttrs (cfg.agentTriggerDir != null) {
        ReadWritePaths = [ cfg.agentTriggerDir ];
      };
    };

    systemd.services.dadboard-cloudflared = lib.mkIf cfg.cloudflareTunnel.enable {
      description = "Cloudflare Tunnel connector for Dadboard (dashboard-managed)";
      after = [ "network-online.target" "caddy.service" ];
      wants = [ "network-online.target" ];
      wantedBy = [ "multi-user.target" ];
      serviceConfig = {
        Type = "simple";
        DynamicUser = true;
        EnvironmentFile = cfg.cloudflareTunnel.tokenEnvFile;
        ExecStart = "${pkgs.cloudflared}/bin/cloudflared tunnel --no-autoupdate run";
        Restart = "always";
        RestartSec = "5s";
        NoNewPrivileges = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        PrivateTmp = true;
      };
    };
  };
}
