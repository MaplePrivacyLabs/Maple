{
  description = "Native Maple desktop app built with GPUI";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    # Fixed Git from the binary cache. An override of the locked recipe has no
    # cached build, so every CI job compiled Git and ran its test suite.
    git-nixpkgs.url = "github:NixOS/nixpkgs/c555305170f8bdcc9d420912c04cdf3d6d61d08c";

    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      nixpkgs,
      git-nixpkgs,
      rust-overlay,
      ...
    }:
    let
      supportedSystems = [
        "aarch64-darwin"
        "aarch64-linux"
        "x86_64-linux"
      ];
      # The pinned Swift compiler cannot compile the macOS CUA bridges with
      # the SDK required for recording. macOS builds use the Xcode dev shell.
      packageSystems = [
        "aarch64-linux"
        "x86_64-linux"
      ];
      forAllSystems = nixpkgs.lib.genAttrs supportedSystems;
      forPackageSystems = nixpkgs.lib.genAttrs packageSystems;
      # The python tool's CPython for the Nix package. The store reference in
      # runtime.json retains exactly this interpreter and its closure; the
      # version must equal scripts/python-runtime.json's.
      mkPythonRuntime =
        pkgs:
        let
          python = pkgs.python314;
          # The tool teaches `sys.executable -m pip install --target …`;
          # nixpkgs' bare interpreter has no pip.
          interpreter = python.withPackages (packages: [ packages.pip ]);
          version = python.version;
          manifest = {
            protocol_version = 1;
            implementation = "cpython";
            inherit version;
            distribution = "nix-${python.name}-${builtins.baseNameOf (toString python)}";
            executable = "${interpreter}/bin/python3.14";
            worker = "worker.py";
          };
        in
        assert version == (builtins.fromJSON (builtins.readFile ./scripts/python-runtime.json)).version;
        pkgs.runCommand "maple-python-${version}" { nativeBuildInputs = [ interpreter ]; } ''
          runtime="$out/share/maple-agent/python"
          mkdir -p "$runtime/licenses"
          cp ${./crates/maple-code-mode/python/worker.py} "$runtime/worker.py"
          cat > "$runtime/runtime.json" <<'JSON'
          ${builtins.toJSON manifest}
          JSON
          tar -xOf ${python.src} Python-${version}/LICENSE > "$runtime/licenses/Python-LICENSE.txt"
          ${interpreter}/bin/python3.14 -I -B -c 'import sys, sysconfig, ssl, sqlite3, ctypes, zlib, bz2, lzma, pip; assert sys.version_info[:3] == tuple(map(int, "${version}".split("."))); assert not sysconfig.get_config_var("Py_GIL_DISABLED")'
        '';
    in
    {
      packages = forPackageSystems (
        system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ (import rust-overlay) ];
          };
          rustToolchain = pkgs.rust-bin.stable.latest.default.override {
            extensions = [
              "clippy"
              "rustfmt"
            ];
          };
          rustPlatform = pkgs.makeRustPlatform {
            cargo = rustToolchain;
            rustc = rustToolchain;
          };
          linuxRuntimeInputs = with pkgs; [
            libxcb
            libxkbcommon
            libglvnd
            mesa
            vulkan-loader
            wayland
            # Embedded CUA drives X11 windows and synthetic input through the
            # Cua Driver SDK's Linux backend. Wayland sessions reach the
            # desktop through the portal and libei, which are pure Rust.
            xorg.libX11
            xorg.libXi
            xorg.libXtst
          ];
          linuxBuildInputs = with pkgs; [
            alsa-lib
            fontconfig
            freetype
          ] ++ linuxRuntimeInputs;
          pythonRuntime = mkPythonRuntime pkgs;
        in
        {
          python-runtime = pythonRuntime;
          default = rustPlatform.buildRustPackage {
            pname = "maple-agent";
            version = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package.version;

            src = pkgs.lib.fileset.toSource {
              root = ../..;
              fileset = pkgs.lib.fileset.unions [
                ./Cargo.lock
                ./Cargo.toml
                ./release-profiles.json
                ./release_profile.rs
                ./app
                ./crates
                ./scripts
                ./dependencies/sqlcipher
                ../../sdk/rust/Cargo.toml
                ../../sdk/rust/src
                ../../sdk/rust/assets
                ../../proxy/Cargo.toml
                ../../proxy/src
              ];
            };

            # Keep the source tree rooted at Maple so sibling path dependencies
            # resolve identically in a pure package and a development checkout.
            cargoRoot = "apps/maple-agent";
            buildAndTestSubdir = "apps/maple-agent";

            cargoLock = {
              lockFile = ./Cargo.lock;
              outputHashes = {
                "libsqlite3-sys-0.38.2" = "sha256-+Ppdrv03WsGQkCcWw6qiwnDnbY/z4ql2O/RSxEdXuyQ=";
                "pake-cpace-0.1.0" = "07ig50fcmrlsccn0pmxk30bznbdqq9fgs01y9qw9881vv34a18gj";
                "gpui-0.3.0" = "sha256-5WgW8gMtW7/Vwmh/t+UmSTI6CSkDbn+63z32xO3PUA8=";
                "wasm_thread-0.3.3" = "sha256-+lRLCIk0S6Y5ORYjDKsYYHia2FtoSoh+rWkQh7mnPBE=";
                "xim-ctext-0.3.0" = "sha256-pRT4Sz1JU9ros47/7pmIW9kosWOGMOItcnNd+VrvnpE=";
                "zed-font-kit-0.14.1-zed" = "sha256-KXygi0olNQi5yM8eaJVykNDtbPMDjT+cWPBF8UrtXR4=";
                "cua-driver-sdk-0.85.1" = "sha256-sYKZ2zTz4DJp4B8FR0osCF07UR6TflI5YTtXUt0y1IQ=";
                "tinfoil-verifier-0.3.1" = "sha256-WPFeUkYXNuUctd8gX8gmHJQt9Qbt8FSKxdXEMiHiINg=";
              };
            };

            nativeBuildInputs = with pkgs; [
              clang
              cmake
              pkg-config
              perl
              python3
            ] ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.makeWrapper ];

            buildInputs =
              [ pkgs.libiconv ]
              ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux linuxBuildInputs;

            cargoBuildFlags = [
              "-p"
              "maple-agent-app"
            ];

            # The upstream CI runs the complete workspace and feature matrix.
            # Keep the package derivation focused on producing the release binary.
            doCheck = false;

            # The python tool finds its CPython beside the binary's bin/.
            postInstall = ''
              mkdir -p "$out/share/maple-agent"
              cp -R ${pythonRuntime}/share/maple-agent/python "$out/share/maple-agent/python"
            '';

            # GPUI loads the Wayland and Vulkan libraries at runtime, so they are
            # not discovered by ELF dependency scanning. Prefer the NixOS GPU
            # driver link and retain Mesa as a portable fallback elsewhere.
            postFixup = pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
              wrapProgram "$out/bin/maple-agent" \
                --prefix LD_LIBRARY_PATH : "${pkgs.addDriverRunpath.driverLink}/lib:${pkgs.lib.makeLibraryPath linuxRuntimeInputs}" \
                --suffix VK_ADD_DRIVER_FILES : "${pkgs.addDriverRunpath.driverLink}/share/vulkan/icd.d:${pkgs.mesa}/share/vulkan/icd.d"
            '';

            meta = {
              description = "Native Maple desktop app built with GPUI";
              homepage = "https://github.com/MaplePrivacyLabs/Maple/tree/master/apps/maple-agent";
              license = pkgs.lib.licenses.mit;
              mainProgram = "maple-agent";
              platforms = packageSystems;
            };
          };
        }
      );

      devShells = forAllSystems (
        system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ (import rust-overlay) ];
          };
          # nixpkgs has dmgbuild 1.6.2, which writes the pBBk record that blanks
          # the DMG background on macOS 26.2+; 1.6.7 no longer writes it.
          pinnedDmgbuild = pkgs.python3Packages.dmgbuild.overridePythonAttrs (old: rec {
            version = "1.6.7";
            src = pkgs.fetchFromGitHub {
              owner = "dmgbuild";
              repo = "dmgbuild";
              rev = "refs/tags/v${version}";
              hash = "sha256-dJHUpMPsYTgJdR3FoIzrH6C/VLWXlktW3o8VXeHxey8=";
            };
          });
          # The locked Nixpkgs still ships Git 2.55.0. Use the fixed 2.56.1
          # that git-nixpkgs serves from the binary cache.
          patchedGit = git-nixpkgs.legacyPackages.${system}.git;
          toolchainFor = targets: pkgs.rust-bin.stable.latest.default.override {
            inherit targets;
            extensions = [
              "clippy"
              "rustfmt"
            ];
          };
          linuxRuntimeInputs = with pkgs; [
            libxcb
            libxkbcommon
            libglvnd
            mesa
            vulkan-loader
            wayland
            # Embedded CUA drives X11 windows and synthetic input through the
            # Cua Driver SDK's Linux backend. Wayland sessions reach the
            # desktop through the portal and libei, which are pure Rust.
            xorg.libX11
            xorg.libXi
            xorg.libXtst
          ];
          linuxBuildInputs = with pkgs; [
            alsa-lib
            fontconfig
            freetype
          ] ++ linuxRuntimeInputs;
          isDarwin = pkgs.stdenv.hostPlatform.isDarwin;
          mkDevShell = if isDarwin then pkgs.mkShellNoCC else pkgs.mkShell;
          portableRuntime =
            if pkgs.stdenv.hostPlatform.isLinux && pkgs.stdenv.hostPlatform.isx86_64 then
              import ./scripts/linux-runtime.nix { inherit pkgs; }
            else
              null;
          xcrun = pkgs.writeShellScriptBin "xcrun" ''
            exec /usr/bin/xcrun "$@"
          '';
          # Agent owns its distribution tools. These fixed
          # hashes also pin the tools used by Research, without importing its
          # Tauri packaging scripts or requiring its flake.
          appimageTools =
            if pkgs.stdenv.hostPlatform.isLinux && pkgs.stdenv.hostPlatform.isx86_64 then
              let
                linuxdeploy = pkgs.fetchurl {
                  url = "https://github.com/tauri-apps/binary-releases/releases/download/linuxdeploy/linuxdeploy-x86_64.AppImage";
                  hash = "sha256-52K+qFyOsNSzUI1G5cHwN/cX0PkwOuO0qvyLBJkfoe8=";
                };
                runtime = pkgs.fetchurl {
                  url = "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64";
                  hash = "sha256-L8qLRDySUQ8Ug6iD9gBhrQm0a5eLJjHIB82HOkfsJg0=";
                };
              in
              pkgs.runCommand "maple-agent-appimage-tools-x86_64" { } ''
                mkdir -p "$out"
                install -m 0755 ${linuxdeploy} "$out/linuxdeploy-x86_64.AppImage"
                install -m 0755 ${runtime} "$out/runtime-x86_64"
              ''
            else
              null;
          workShell = rustToolchain: mkDevShell {
            env = pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
              # The dev shell installs no libraries in outputs/out. Adding it
              # to RUNPATH makes otherwise identical binaries checkout-local.
              NIX_NO_SELF_RPATH = "1";
            };

            packages = with pkgs; [
              clang
              cmake
              pkg-config
              rustToolchain
              just
              python3
              perl
              # Reproduce the pinned SQLCipher amalgamation and audit its graph.
              patchedGit
              gnupg
              tcl
              gnumake
              cargo-deny
            ]
            ++ pkgs.lib.optionals isDarwin [ xcrun pinnedDmgbuild ]
            ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
              pkgs.binutils
              # Release builds link against an old glibc floor (build-release.sh).
              pkgs.cargo-zigbuild
              pkgs.patchelf
              pkgs.squashfsTools
              pkgs.zig
            ];

            buildInputs =
              [ pkgs.libiconv ]
              ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux linuxBuildInputs;

            shellHook = ''
              # Cargo can prefer rustup proxies in CARGO_HOME/bin over PATH
              # for external subcommands. Keep fmt/clippy on this Nix compiler.
              export RUSTUP_TOOLCHAIN="${rustToolchain}"
              if [ -z "''${CI:-}" ] \
                && [ "''${MAPLE_DISABLE_SHARED_CARGO_BUILD_DIR:-0}" != "1" ] \
                && [ -z "''${CARGO_BUILD_BUILD_DIR:-}" ] \
                && command -v rustc >/dev/null 2>&1; then
                maple_agent_rust_host="$(rustc -vV | awk '/^host:/{print $2}')"
                maple_agent_rust_version="$(rustc --version | awk '{print $2}')"
                export CARGO_BUILD_BUILD_DIR="$HOME/.cache/cargo-build/maple-agent/''${maple_agent_rust_host}/rust-''${maple_agent_rust_version}"
                unset maple_agent_rust_host maple_agent_rust_version
              fi
              if [ -n "''${CARGO_BUILD_BUILD_DIR:-}" ]; then
                echo "Maple Agent Cargo build cache: $CARGO_BUILD_BUILD_DIR"
              fi
            '' + pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
              export LD_LIBRARY_PATH="${pkgs.addDriverRunpath.driverLink}/lib:${pkgs.lib.makeLibraryPath linuxRuntimeInputs}''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
              export VK_ADD_DRIVER_FILES="${pkgs.addDriverRunpath.driverLink}/share/vulkan/icd.d:${pkgs.mesa}/share/vulkan/icd.d''${VK_ADD_DRIVER_FILES:+:$VK_ADD_DRIVER_FILES}"
              # run-linux-payload.sh runs release binaries on this runtime.
              export MAPLE_AGENT_LINUX_GLIBC="${pkgs.glibc}"
              export MAPLE_AGENT_LINUX_RUNTIME_PATH="${pkgs.lib.makeLibraryPath (linuxBuildInputs ++ [ pkgs.stdenv.cc.cc.lib ])}"
            '' + pkgs.lib.optionalString (portableRuntime != null) ''
              # Instantiate the pinned runtime here, but build it only when
              # packaging requests it. Lint/test shells need no library rebuild.
              export MAPLE_AGENT_LINUX_RUNTIME_CLOSURE_DRV="${builtins.unsafeDiscardOutputDependency portableRuntime.runtimePaths.drvPath}"
            '' + pkgs.lib.optionalString (appimageTools != null) ''
              export MAPLE_AGENT_APPIMAGE_TOOLS="${appimageTools}"
            '' + pkgs.lib.optionalString isDarwin ''
              maple_nix_valid_developer_dir() {
                [ -d "$1" ] \
                  && [ -x "$1/usr/bin/xcodebuild" ] \
                  && DEVELOPER_DIR="$1" /usr/bin/xcrun --sdk macosx --show-sdk-path >/dev/null 2>&1
              }

              maple_nix_developer_dir=""
              if [ -n "''${MAPLE_NIX_XCODE_VERSION:-}" ]; then
                maple_nix_developer_dir="/Applications/Xcode_''${MAPLE_NIX_XCODE_VERSION}.app/Contents/Developer"
                if ! maple_nix_valid_developer_dir "$maple_nix_developer_dir"; then
                  echo "Maple Nix shell: Xcode ''${MAPLE_NIX_XCODE_VERSION} was not found at $maple_nix_developer_dir." >&2
                  echo "Install that version, or unset MAPLE_NIX_XCODE_VERSION and set DEVELOPER_DIR to a full Xcode installation." >&2
                  exit 1
                fi
              elif [ -n "''${DEVELOPER_DIR:-}" ] && maple_nix_valid_developer_dir "$DEVELOPER_DIR"; then
                maple_nix_developer_dir="$DEVELOPER_DIR"
              elif maple_nix_valid_developer_dir "/Applications/Xcode.app/Contents/Developer"; then
                maple_nix_developer_dir="/Applications/Xcode.app/Contents/Developer"
              else
                maple_nix_selected_developer_dir="$(DEVELOPER_DIR= /usr/bin/xcode-select -p 2>/dev/null || true)"
                if maple_nix_valid_developer_dir "$maple_nix_selected_developer_dir"; then
                  maple_nix_developer_dir="$maple_nix_selected_developer_dir"
                else
                  echo "Maple Nix shell: no full Xcode installation was found." >&2
                  echo "Install Xcode, select it with xcode-select, or set MAPLE_NIX_XCODE_VERSION/DEVELOPER_DIR." >&2
                  exit 1
                fi
              fi

              export DEVELOPER_DIR="$maple_nix_developer_dir"
              export SDKROOT="$(/usr/bin/xcrun --sdk macosx --show-sdk-path)"
              # Native Rust dependencies such as aws-lc ask cc-rs to compile
              # against the macOS SDK. Point cc-rs at Xcode's actual compiler
              # so it recognizes the Apple toolchain and supplies -isysroot;
              # nixpkgs' generic clang wrapper cannot infer that SDK boundary.
              export CC="$(/usr/bin/xcrun --find clang)"
              export CXX="$(/usr/bin/xcrun --find clang++)"
              # Rust links through `cc`, which is nixpkgs' clang wrapper and its
              # older ld64. That ld64 cannot read the macOS 27 SDK's .tbd stubs
              # (they list the arm64e.x1 architecture), so link with Xcode too.
              export CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER="$CC"
              export CARGO_TARGET_X86_64_APPLE_DARWIN_LINKER="$CC"
              export PATH="${xcrun}/bin:$PATH"

              unset maple_nix_developer_dir maple_nix_selected_developer_dir
              unset -f maple_nix_valid_developer_dir
            '';
          };
        in
        {
          default = workShell (toolchainFor [ ]);
          # The caller supplies an Android SDK/NDK (including Android
          # Studio's SDK on Apple Silicon). Keep Rust pinned with Work.
          android = (workShell (toolchainFor [
            "aarch64-linux-android"
            "x86_64-linux-android"
          ])).overrideAttrs (_: {
            JAVA_HOME = pkgs.jdk21.home;
          });
        }
        // pkgs.lib.optionalAttrs isDarwin (rec {
          # Keep the upstream source and graph locked. iOS cannot import
          # SystemConfiguration's macOS dynamic store, even if Work injects
          # its own system resolver. Remove the reader only in this shell.
          ios =
            let
              dns = pkgs.lib.findSingle
                (p: p.name == "n0-dns-resolver" && p.version == "0.1.2")
                (throw "Recheck the iOS DNS patch against Cargo.lock")
                (throw "Ambiguous DNS dependency")
                (builtins.fromTOML (builtins.readFile ./Cargo.lock)).package;
              archive = pkgs.fetchurl {
                url = "https://static.crates.io/crates/${dns.name}/${dns.name}-${dns.version}.crate";
                sha256 = dns.checksum;
              };
              iosDns = pkgs.runCommand "work-ios-dns-${dns.version}" {
                nativeBuildInputs = [ pkgs.gnutar pkgs.gzip pkgs.patch ];
              } ''
                mkdir "$out"
                tar -xzf ${archive} -C "$out" --strip-components=1
                cd "$out"
                patch -p1 < ${./scripts/ios-system-dns.patch}
              '';
            in
            (workShell (toolchainFor [ "aarch64-apple-ios" "aarch64-apple-ios-sim" ])).overrideAttrs (_: {
              MAPLE_IOS_DNS = iosDns;
            });
          ios-simulator = ios;
        })
      );
    };
}
