{
  description = "omashu-voice: live voice effects published as a PipeWire virtual microphone";

  # Offered to `nix run`/`nix build` users of this flake (Nix asks before trusting it).
  # NixOS installs configure the cache in nix.settings instead (see the README).
  nixConfig = {
    extra-substituters = [ "https://omashu-voice.cachix.org" ];
    extra-trusted-public-keys = [ "omashu-voice.cachix.org-1:yFdY61JDTJzSkxaZag49ldqx7V9UcHoXXeYb7DmQjoE=" ];
  };

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs, ... }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      # Libraries winit and wgpu load at runtime with dlopen.
      runtimeLibs = with pkgs; [
        wayland
        libxkbcommon
        vulkan-loader
        libGL
        libx11
        libxcursor
        libxi
        libxrandr
      ];
      desktopItem = pkgs.makeDesktopItem {
        name = "omashu-voice";
        desktopName = "Omashu Voice";
        comment = "Live voice effects as a virtual microphone";
        exec = "omashu-voice";
        categories = [ "AudioVideo" "Audio" ];
        startupWMClass = "omashu-voice";
      };
      package = pkgs.rustPlatform.buildRustPackage {
        pname = "omashu-voice";
        version = "0.1.0";
        src = ./.;
        cargoLock.lockFile = ./Cargo.lock;

        nativeBuildInputs = with pkgs; [
          pkg-config
          rustPlatform.bindgenHook
          makeWrapper
        ];
        buildInputs = [ pkgs.pipewire ] ++ runtimeLibs;

        # Tests that need a running PipeWire are marked #[ignore] and stay skipped here.
        checkPhase = ''
          runHook preCheck
          cargo test --release
          runHook postCheck
        '';

        postInstall = ''
          install -Dm644 ${desktopItem}/share/applications/omashu-voice.desktop \
            $out/share/applications/omashu-voice.desktop
        '';

        postFixup = ''
          wrapProgram $out/bin/omashu-voice \
            --prefix LD_LIBRARY_PATH : ${pkgs.lib.makeLibraryPath runtimeLibs}
        '';

        meta.mainProgram = "omashu-voice";
      };
    in
    {
      # The Rust toolchain comes from rustup (`rustup default stable`), not from this shell.
      devShells.${system}.default = pkgs.mkShell {
        packages = with pkgs; [ pkg-config clang pipewire ];
        buildInputs = [ pkgs.pipewire ];
        # pipewire-sys generates its bindings with bindgen, which needs libclang.
        LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";
        LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;
      };

      packages.${system} = {
        default = package;
        omashu-voice = package;
      };

      apps.${system}.default = {
        type = "app";
        program = "${package}/bin/omashu-voice";
      };

      nixosModules = rec {
        default = import ./nix/module.nix { inherit package; };
        omashu-voice = default;
      };

      overlays.default = final: _prev: {
        omashu-voice = self.packages.${final.system}.omashu-voice;
      };

      checks.${system}.module-eval =
        let
          evaluated = nixpkgs.lib.nixosSystem {
            inherit system;
            modules = [
              self.nixosModules.default
              {
                system.stateVersion = "25.11";
                services.pipewire.enable = true;
                programs.omashu-voice.enable = true;
              }
            ];
          };
        in
        assert builtins.elem package evaluated.config.environment.systemPackages;
        pkgs.runCommand "omashu-voice-module-eval" { } "touch $out";
    };
}
