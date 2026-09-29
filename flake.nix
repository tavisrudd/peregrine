{
  description = "Standalone read-only Org viewer";

  inputs.nixpkgs.url = "nixpkgs";

  outputs = { self, nixpkgs }:
    let
      # Keep only systems the locked nixpkgs still exposes; nixpkgs 26.11
      # dropped x86_64-darwin, and evaluating it throws.
      systems = builtins.filter (system: builtins.elem system nixpkgs.lib.systems.flakeExposed)
        [ "x86_64-linux" "aarch64-linux" "x86_64-darwin" "aarch64-darwin" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in {
      packages = forAllSystems (pkgs:
        let
          orgView = pkgs.rustPlatform.buildRustPackage {
            pname = "org-view";
            version = "0.1.0";
            src = self;
            cargoLock.lockFile = ./Cargo.lock;
            nativeBuildInputs = [ pkgs.makeWrapper pkgs.git pkgs.ripgrep pkgs.delta ];
            postInstall = ''
              wrapProgram "$out/bin/org-view" --prefix PATH : "${pkgs.lib.makeBinPath [ pkgs.coreutils pkgs.ripgrep pkgs.git pkgs.delta pkgs.xdg-utils ]}"
              ln -s org-view "$out/bin/ov"
              ln -s org-view "$out/bin/c-org-preview"
            '';
          };
        in {
          default = orgView;
          org-view = orgView;
        });
    };
}
