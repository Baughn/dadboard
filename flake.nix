{
  description = "Dadboard — wall-mounted dashboard, Rust server, and Android Device Owner shell";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      systems = [ "aarch64-darwin" "x86_64-linux" "aarch64-linux" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f system);
    in
    {
      nixosModules.default = import ./nixos/dadboard.nix;

      devShells = forAllSystems (system:
        let
          pkgs = import nixpkgs {
            inherit system;
            config = {
              allowUnfree = true;
              android_sdk.accept_license = true;
            };
          };

          androidComposition = pkgs.androidenv.composeAndroidPackages {
            platformVersions = [ "36" ];
            buildToolsVersions = [ "35.0.0" "36.0.0" ];
            includeEmulator = false;
            includeNDK = false;
            includeSystemImages = false;
          };
          androidSdk = androidComposition.androidsdk;
          androidHome = "${androidSdk}/libexec/android-sdk";
        in
        {
          default = pkgs.mkShell {
            packages = [
              # Rust server toolchain
              pkgs.rustc
              pkgs.cargo
              pkgs.clippy
              pkgs.rustfmt

              # Android shell toolchain + SDK (no Android Studio needed)
              pkgs.jdk17
              pkgs.gradle
              pkgs.android-tools
              androidSdk

              # Web UI, SQLite inspection & TV probe tooling
              pkgs.nodejs_24
              pkgs.sqlite
              pkgs.uv
              pkgs.python3
            ];

            JAVA_HOME = "${pkgs.jdk17.home}";
            ANDROID_HOME = androidHome;
            ANDROID_SDK_ROOT = androidHome;
            GRADLE_OPTS = "-Dorg.gradle.project.android.aapt2FromMavenOverride=${androidHome}/build-tools/35.0.0/aapt2";
          };

          # Lightweight shell without Android SDK (fast fallback for Rust/Web/Kotlin :core tests)
          lite = pkgs.mkShell {
            packages = [
              pkgs.rustc
              pkgs.cargo
              pkgs.clippy
              pkgs.rustfmt
              pkgs.jdk17
              pkgs.gradle
              pkgs.android-tools
              pkgs.nodejs_24
              pkgs.sqlite
              pkgs.uv
              pkgs.python3
            ];
            JAVA_HOME = "${pkgs.jdk17.home}";
          };
        });
    };
}
