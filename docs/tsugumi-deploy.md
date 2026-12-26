# Deploying Dadboard on `tsugumi` (`~/nixos`)

This guide wires `dadboard-server`, Caddy (`dad.brage.info` + Authelia), Cloudflare Tunnel, and `agenix` secrets into `~/nixos` matching `tsugumi`'s exact conventions.

---

## 1. Create `agenix` Secrets (Back Up All `.local/` Keys to Dublin!)

Encrypt these secrets in `~/nixos/secrets/`:

1. **`dadboard.env.age`** (owned by `dadboard`, mode `0400`):
   ```ini
   DADBOARD_TABLET_TOKEN=<contents of .local/keys/tablet-token.txt>
   DADBOARD_DISCORD_WEBHOOK_URL=<your raw Discord webhook URL>
   ```
2. **`dadboard-altibox-adbkey.age`** (owned by `dadboard`, mode `0400`):
   - Exact contents of `.local/altibox/adb-home/.android/adbkey`
3. **`dadboard-altibox-adbkey.pub.age`** (owned by `dadboard`, mode `0444`):
   - Exact contents of `.local/altibox/adb-home/.android/adbkey.pub`
4. **`dadboard-cloudflared.json.age`** (owned by `cloudflared`, mode `0400`):
   - Generated once via `cloudflared tunnel create dadboard` + `cloudflared tunnel route dns dadboard dad.brage.info`

Also back up safely (outside git, e.g. encrypted on `tsugumi` / password manager):
- `.local/keys/bundle-signing-key.pem` (P-256 ECDSA bundle signing private key)
- `.local/keys/dadboard-release.jks` + `.local/keys/keystore-pass.txt` (Android release keystore)
- `.local/keys/tier2-pin.txt` (4-digit Wi-Fi recovery PIN)
- `.local/altibox/dadboard-tv-{cert,key}.pem` (secondary `androidtvremote2` mTLS cert/key)

---

## 2. Add `dadboard` Flake Input in `~/nixos/flake.nix`

```nix
inputs = {
  # ...
  dadboard.url = "github:Baughn/dadboard"; # or path:/home/svein/dev/dadboard
  dadboard.inputs.nixpkgs.follows = "nixpkgs";
};
```

> **Note:** The NixOS module for `tsugumi` now lives directly in `Baughn/machine-config` (`machines/tsugumi/dadboard.nix`); `dadboard` no longer exports `nixosModules.default`. Future NixOS changes go through `machine-config`.

---

## 3. Add `machines/tsugumi/dadboard.nix`

```nix
{ config, pkgs, inputs, ... }:

{
  age.secrets = {
    "dadboard.env" = {
      file = ../../secrets/dadboard.env.age;
      owner = "dadboard";
      mode = "0400";
    };
    "dadboard-altibox-adbkey" = {
      file = ../../secrets/dadboard-altibox-adbkey.age;
      owner = "dadboard";
      mode = "0400";
    };
    "dadboard-altibox-adbkey.pub" = {
      file = ../../secrets/dadboard-altibox-adbkey.pub.age;
      owner = "dadboard";
      mode = "0444";
    };
    "dadboard-cloudflared.json" = {
      file = ../../secrets/dadboard-cloudflared.json.age;
      owner = "cloudflared";
      mode = "0400";
    };
  };

  services.dadboard = {
    enable = true;
    package = pkgs.callPackage "${inputs.dadboard}/server" { };
    bind = "127.0.0.1:8787";
    adbTunnelPort = 15555;
    environmentFile = config.age.secrets."dadboard.env".path;
    adbPrivateKeyFile = config.age.secrets."dadboard-altibox-adbkey".path;
    adbPublicKeyFile = config.age.secrets."dadboard-altibox-adbkey.pub".path;
    familyContacts = "Svein=+353 ...;Søster=+47 ...";

    cloudflareTunnel = {
      enable = true;
      hostname = "dad.brage.info";
      tunnelId = "<YOUR-TUNNEL-UUID>";
      credentialsFile = config.age.secrets."dadboard-cloudflared.json".path;
    };
  };
}
```

---

## 4. Add `dad.brage.info` to `machines/tsugumi/caddy.nix`

Gate the family curation UI (`/`, `/api/family/*`) behind Authelia (`import password`) while letting the tablet's per-device bearer token authenticate `/api/tablet/*` directly:

```caddyfile
dad.brage.info {
  import headers

  handle /api/tablet/* {
    reverse_proxy 127.0.0.1:8787
  }

  handle /healthz {
    reverse_proxy 127.0.0.1:8787
  }

  handle {
    import password
    reverse_proxy 127.0.0.1:8787
  }
}
```

---

## 5. Publish Signed Web Bundle (`v1`) on `tsugumi`

```sh
sudo -u dadboard dadboard-server pack-bundle \
  /path/to/dadboard/web/app \
  /path/to/bundle-signing-key.pem \
  /var/lib/dadboard/dadboard.sqlite \
  v1 1 1
```

Then notify the tablet from the Family UI (**Synk tavle nå**) or restart `dadboard.service`; `:ops` downloads, verifies `SHA256withECDSA`, installs atomically into `slot_a`, and runs the 120s `TRIAL` → `PROMOTED` watchdog.
