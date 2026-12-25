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

    familyContacts = lib.mkOption {
      type = lib.types.str;
      default = "";
      description = "Semicolon-separated Name=Phone list shown on the board (e.g. 'Svein=+353 ...;Søster=+47 ...').";
    };

    cloudflareTunnel = {
      enable = lib.mkEnableOption "Cloudflare Tunnel ingress for dad.brage.info -> local Caddy";
      hostname = lib.mkOption {
        type = lib.types.str;
        default = "dad.brage.info";
      };
      tunnelId = lib.mkOption {
        type = lib.types.str;
        default = "";
        description = "Cloudflare Tunnel UUID (from `cloudflared tunnel create dadboard`).";
      };
      credentialsFile = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        description = "agenix secret path for the cloudflared tunnel credentials JSON.";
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
      path = [ pkgs.android-tools ];

      preStart = lib.optionalString (cfg.adbPrivateKeyFile != null) ''
        mkdir -p /var/lib/dadboard/adb-home/.android
        install -m 0600 ${lib.escapeShellArg cfg.adbPrivateKeyFile} /var/lib/dadboard/adb-home/.android/adbkey
        ${lib.optionalString (cfg.adbPublicKeyFile != null) ''
          install -m 0644 ${lib.escapeShellArg cfg.adbPublicKeyFile} /var/lib/dadboard/adb-home/.android/adbkey.pub
        ''}
      '';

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
        ];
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
      };
    };

    services.cloudflared = lib.mkIf cfg.cloudflareTunnel.enable {
      enable = true;
      tunnels.${cfg.cloudflareTunnel.tunnelId} = {
        credentialsFile = cfg.cloudflareTunnel.credentialsFile;
        default = "http_status:404";
        ingress = {
          ${cfg.cloudflareTunnel.hostname} = {
            service = "https://127.0.0.1:443";
            originRequest.originServerName = cfg.cloudflareTunnel.hostname;
          };
        };
      };
    };
  };
}
