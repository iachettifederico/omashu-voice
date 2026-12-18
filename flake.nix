{
  description = "omashu-voice: live voice effects published as a PipeWire virtual microphone";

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
    };
}
