{
  description = "Read-only terminal viewer for Org, Markdown, and source files";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  inputs.rust-overlay = {
    url = "github:oxalica/rust-overlay";
    inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs = { self, nixpkgs, rust-overlay }:
    let
      # Keep only systems the locked nixpkgs still exposes; nixpkgs 26.11
      # dropped x86_64-darwin, and evaluating it throws.
      systems = builtins.filter (system: builtins.elem system nixpkgs.lib.systems.flakeExposed)
        [ "x86_64-linux" "aarch64-linux" "x86_64-darwin" "aarch64-darwin" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f (import nixpkgs {
        inherit system;
        overlays = [ rust-overlay.overlays.default ];
      }));
      cargoToml = nixpkgs.lib.importTOML ./Cargo.toml;
    in {
      packages = forAllSystems (pkgs:
        let
          lib = pkgs.lib;
          # Tools peregrine runs at runtime. xdg-open exists only on Linux;
          # the code still calls it on macOS, where it fails.
          runtimeTools = [ pkgs.ripgrep pkgs.git pkgs.delta ]
            ++ lib.optional pkgs.stdenv.hostPlatform.isLinux pkgs.xdg-utils;
          # The toolchain file is the one source of the compiler version, so
          # deploys compile with the compiler that checkouts and tests use.
          toolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
          rustPlatform = pkgs.makeRustPlatform {
            cargo = toolchain;
            rustc = toolchain;
          };
          peregrine = rustPlatform.buildRustPackage {
            pname = cargoToml.package.name;
            version = cargoToml.package.version;
            src = self;
            cargoLock.lockFile = ./Cargo.lock;
            cargoBuildFlags = [ "-p" "pere-bin" ];
            nativeBuildInputs = [ pkgs.makeWrapper ];
            # The thin pere binary embeds these (the source has no .git
            # here); --version and the on-disk log report them.
            PERE_BUILD_REV = self.shortRev or self.dirtyShortRev or "unknown";
            PERE_BUILD_DIRTY = if self ? shortRev then "0" else "1";
            # Every commit on main passes `make test` before it lands, and
            # `make deploy` ships committed main, so the package skips its
            # own test pass: it compiled the crate a second time in release
            # (about 40 per cent of a deploy). With doCheck turned back on,
            # the tests need git, rg and delta.
            doCheck = false;
            meta.mainProgram = "pere";
            # One user on one host: build for its CPU (Tavis, 2026-10-22).
            # scripts/retain-bin.sh does the same, so retained controls match
            # deploys.
            RUSTFLAGS = "-C target-cpu=native";
            nativeCheckInputs = [ pkgs.git pkgs.ripgrep pkgs.delta ];
            postInstall = ''
              wrapProgram "$out/bin/pere" --prefix PATH : "${lib.makeBinPath runtimeTools}"
              install -Dm644 README.md "$out/share/doc/peregrine/README.md"
              install -Dm644 shell/bash-completion.bash "$out/share/peregrine/shell/bash-completion.bash"
              install -Dm644 shell/pick-common.bash "$out/share/peregrine/shell/pick-common.bash"
              install -Dm644 shell/bash-zoxide.bash "$out/share/peregrine/shell/bash-zoxide.bash"
              install -Dm644 shell/bash-session.bash "$out/share/peregrine/shell/bash-session.bash"
              install -Dm644 shell/pick-files.py "$out/share/peregrine/shell/pick-files.py"
              substituteInPlace "$out/share/peregrine/shell/pick-common.bash" \
                --replace-fail ':-python3}' ':-${pkgs.python3}/bin/python3}'
              makeWrapper "$out/bin/pere" "$out/bin/pere-tmux-pick" \
                --add-flags "tmux-pick" \
                --prefix PATH : "$out/bin:${lib.makeBinPath [ pkgs.tmux ]}"
              ln -s pere "$out/bin/p"
            '';
          };
        in {
          default = peregrine;
          inherit peregrine;
        });

      # Python with pyte for scripts/bench_fast.py and the other pyte-based
      # scripts: `nix develop .#bench --command python3 scripts/bench_fast.py ...`.
      devShells = forAllSystems (pkgs: {
        bench = pkgs.mkShell {
          packages = [ (pkgs.python3.withPackages (p: [ p.pyte ])) ];
        };
      });
    };
}
