{
  description = "Read-only terminal viewer for Org, Markdown, and source files";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  inputs.rust-overlay = {
    url = "github:oxalica/rust-overlay";
    inputs.nixpkgs.follows = "nixpkgs";
  };
  # Builds dependencies in their own derivation, reused across deploys.
  inputs.crane.url = "github:ipetkov/crane";

  outputs = { self, nixpkgs, rust-overlay, crane }:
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
          craneLib = (crane.mkLib pkgs).overrideToolchain (_: toolchain);
          # Only what the release build reads. notes/, docs/ (bar the logo),
          # scripts/, benchmarks and tests/ stay out, and so do shell/ and
          # README.md, which the final package installs: a change to any of
          # them leaves the compiled binary's derivation unchanged. The
          # explicit list also keeps target/ (a symlink into ~/.cache) out.
          # Test code embeds tests/fixtures and scripts/; add them back if
          # doCheck is turned on.
          src = lib.fileset.toSource {
            root = ./.;
            fileset = lib.fileset.unions [
              ./Cargo.toml
              ./Cargo.lock
              ./build.rs
              ./rust-toolchain.toml
              ./src
              ./crates
              ./vendor
              ./docs/logo
              ./browser-demo/examples
              ./examples
            ];
          };
          # Shared by the dependency build and the final build; any
          # difference (RUSTFLAGS above all) would make Cargo rebuild the
          # dependencies.
          commonArgs = {
            inherit src;
            pname = cargoToml.package.name;
            version = cargoToml.package.version;
            strictDeps = true;
            cargoExtraArgs = "--locked -p pere-bin";
            # Every commit on main passes `make test` before it lands, and
            # `make deploy` ships committed main, so the package skips its
            # own test pass: it compiled the crate a second time in release
            # (about 40 per cent of a deploy). With doCheck turned back on,
            # the tests need git, rg and delta (and see src above).
            doCheck = false;
            # One user on one host: build for its CPU (Tavis, 2026-10-22).
            # scripts/retain-bin.sh does the same, so retained controls match
            # deploys.
            RUSTFLAGS = "-C target-cpu=native";
          };
          # Compiled third-party crates. Its inputs are Cargo.toml/Cargo.lock
          # (crane stubs out the workspace sources), the toolchain and
          # RUSTFLAGS, so it is reused until one of those changes.
          # scripts/deploy.sh keeps a GC root on it.
          peregrine-deps = craneLib.buildDepsOnly commonArgs;
          # The compiled binary alone. It carries no commit ID (build.rs
          # records "unknown" without git or PERE_BUILD_REV), so a commit that
          # leaves its source list alone reuses it. scripts/deploy.sh keeps a
          # GC root on it.
          peregrine-bin = craneLib.buildPackage (commonArgs // {
            cargoArtifacts = peregrine-deps;
          });
          # "REV" or "REV dirty", as BuildIdentity::or_installed reads it.
          buildIdentity =
            if self ? shortRev then self.shortRev
            else if self ? dirtyShortRev then "${lib.removeSuffix "-dirty" self.dirtyShortRev} dirty"
            else "unknown";
          # What the profile installs, built in seconds from the binary:
          # the binary is copied, not linked, because the help screen finds
          # the README relative to the executable's real path, and so does
          # the build identity (BuildIdentity::or_installed).
          peregrine = pkgs.runCommand "${cargoToml.package.name}-${cargoToml.package.version}" {
            nativeBuildInputs = [ pkgs.makeWrapper ];
            meta.mainProgram = "pere";
          } ''
            install -Dm755 ${peregrine-bin}/bin/pere "$out/bin/pere"
            wrapProgram "$out/bin/pere" --prefix PATH : "${lib.makeBinPath runtimeTools}"
            ln -s pere "$out/bin/p"
            makeWrapper "$out/bin/pere" "$out/bin/pere-tmux-pick" \
              --add-flags "tmux-pick" \
              --prefix PATH : "$out/bin:${lib.makeBinPath [ pkgs.tmux ]}"
            install -Dm644 ${./README.md} "$out/share/doc/peregrine/README.md"
            for file in cli.md navigation.md configuration.md diagnostics.md deploy.md; do
              install -Dm644 "${./docs/guide}/$file" "$out/share/doc/peregrine/docs/guide/$file"
            done
            for file in bash-completion.bash pick-common.bash bash-zoxide.bash bash-session.bash pick-files.py; do
              install -Dm644 "${./shell}/$file" "$out/share/peregrine/shell/$file"
            done
            substituteInPlace "$out/share/peregrine/shell/pick-common.bash" \
              --replace-fail ':-python3}' ':-${pkgs.python3}/bin/python3}'
            # The commit pere --version and the on-disk log report.
            printf '%s\n' ${lib.escapeShellArg buildIdentity} > "$out/share/peregrine/build-identity"
          '';
        in {
          default = peregrine;
          inherit peregrine peregrine-bin peregrine-deps;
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
