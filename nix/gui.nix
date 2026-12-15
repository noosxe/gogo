# The desktop GUI packages, Linux only (design 24 §5, §7; #552):
#   nix run .#gogo-gui          the application
#   nix run .#gogo-gui-fixture  the same on fictional data, for host passes
# Separate from ./app.nix, so the CLI package stays free of GUI code.
{
  pkgs,
  crane,
  # Build with the `fixture` feature. Off in the real package (#613), which
  # carries no fictional data.
  fixture ? false,
}:

let
  inherit (pkgs) lib;
  common = import ./rust-common.nix { inherit pkgs crane; };
  inherit (common) craneLib;

  # gog-warp: openssl-sys, and bindgen over xdelta3 (see ./app.nix).
  buildDeps = {
    nativeBuildInputs = [
      pkgs.pkg-config
      pkgs.rustPlatform.bindgenHook
    ];
    buildInputs = [ pkgs.openssl ];
  };

  # One for both packages: `fixture` only changes workspace crates, and the
  # dependency build stubs those. So nothing here may depend on `fixture`.
  # The test build takes the whole package: stub sources have no `--test cli`.
  cargoArtifacts = craneLib.buildDepsOnly (common.args // common.depsArgs // buildDeps // {
    pname = "gogo-gui";
    buildPhaseCargoCommand = "cargoWithProfile build --locked -p gogo-gui";
    checkPhaseCargoCommand = "cargoWithProfile test --locked -p gogo-gui --no-run";
  });

  features = lib.optionalString fixture "--features fixture";

  # The fixture package's command always passes `--fixture`: without it the
  # window would read the real account. It has its own name, so both packages
  # can be installed together.
  command = if fixture then "gogo-gui-fixture" else "gogo-gui";
  binary = if fixture then "libexec/gogo-gui" else "bin/gogo-gui";

  # The real package's desktop entry and icon (#717), named after the window's
  # app id. The fixture installs neither, so no launcher offers it.
  assets = "crates/gogo-gui/assets/linux";
  iconSizes = "16 24 32 48 64 128 256";

  # What winit, softbuffer and wgpu dlopen. Each dlopen comes from the
  # executable itself (the crates are linked into it), so its RUNPATH finds
  # them, and nothing the GUI starts inherits a LD_LIBRARY_PATH. GPU drivers
  # come from /run/opengl-driver, which the loader and libglvnd already read.
  # Fonts are bundled.
  runtimeLibraries = [
    pkgs.wayland         # libwayland-client, libwayland-egl
    pkgs.libxkbcommon    # libxkbcommon, libxkbcommon-x11
    pkgs.vulkan-loader   # libvulkan
    pkgs.libglvnd        # libEGL, wgpu's GL fallback
    pkgs.libx11          # libX11, libX11-xcb
    pkgs.libxcb
    pkgs.libxcursor
    pkgs.libxi
  ];
in
craneLib.buildPackage (common.args // buildDeps // {
  pname = command;
  inherit cargoArtifacts;
  passthru = { inherit cargoArtifacts; };

  cargoExtraArgs = "--locked -p gogo-gui ${features}";
  # `--render-png` against the committed goldens, `--check-skin` and the exit
  # codes. The tests turn `fixture` on for their own build (the crate's
  # dev-dependency on itself); the installed binary is the build phase's. The
  # rest of the GUI crates' tests run in CI's `gui` job.
  cargoTestExtraArgs = "--test cli";

  nativeBuildInputs = buildDeps.nativeBuildInputs
    ++ [ (if fixture then pkgs.makeBinaryWrapper else pkgs.librsvg) ];

  postInstall = if fixture then ''
    mkdir -p $out/libexec
    mv $out/bin/gogo-gui $out/${binary}
    makeBinaryWrapper $out/${binary} $out/bin/${command} --add-flags --fixture
  '' else ''
    install -Dm644 ${assets}/gogo-gui.desktop -t $out/share/applications
    install -Dm644 ${assets}/gogo-gui.svg -t $out/share/icons/hicolor/scalable/apps
    for size in ${iconSizes}; do
      dir=$out/share/icons/hicolor/''${size}x$size/apps
      mkdir -p $dir
      rsvg-convert -w $size -h $size -o $dir/gogo-gui.png ${assets}/gogo-gui.svg
    done
  '';

  # After fixup's RPATH shrinking, which would drop what is only dlopened.
  postFixup = ''
    patchelf --add-rpath ${lib.makeLibraryPath runtimeLibraries} $out/${binary}
  '';

  # What the installed files do, beyond what the tests' own build shows.
  doInstallCheck = true;
  nativeInstallCheckInputs = [ (if fixture then pkgs.python3 else pkgs.desktop-file-utils) ];
  installCheckPhase = ''
    runHook preInstallCheck

    gui=$out/bin/${command}
    "$gui" --version
    for skin in crates/gogo-skins/skins/*/; do
      "$gui" --check-skin "$skin"
    done

    rpath=$(patchelf --print-rpath $out/${binary})
    for dir in ${lib.concatMapStringsSep " " (p: "${lib.getLib p}/lib") runtimeLibraries}; do
      case ":$rpath:" in
        *":$dir:"*) ;;
        *) echo "RUNPATH lacks $dir"; exit 1 ;;
      esac
    done
  '' + (if fixture then ''
    # The installed binary draws what the golden holds.
    "$gui" --render-png "$TMPDIR/shell.png"
    python3 -I ${./gui-golden-check.py} ${../scripts/linux-e2e-helper.py} \
      crates/gogo-gui-testkit/tests/goldens/default-shell@1x.png "$TMPDIR/shell.png"

    for dir in applications icons; do
      if [ -e $out/share/$dir ]; then
        echo "the fixture package has share/$dir"
        exit 1
      fi
    done

    # The headless runner's list of controls is here (the check below is not vacuous).
    grep -qaF GOGO_GUI_TARGETS $out/${binary}
  '' else ''
    # No fictional data in the real package: a usage error.
    status=0
    "$gui" --render-png "$TMPDIR/shell.png" || status=$?
    if [ "$status" != 2 ]; then
      echo "--render-png exited $status, not 2: is the fixture feature on?"
      exit 1
    fi
    # Nor the headless runner's list of controls: it ships only with fictional data.
    if grep -qaF GOGO_GUI_TARGETS $out/${binary}; then
      echo "the real package can write a targets file: is the fixture feature on?"
      exit 1
    fi

    entry=$out/share/applications/gogo-gui.desktop
    desktop-file-validate "$entry"
    # The command, with or without arguments after it.
    grep -Eq '^Exec=${command}( |$)' "$entry"
    test -x $out/bin/${command}
    test -s $out/share/icons/hicolor/scalable/apps/gogo-gui.svg
    for size in ${iconSizes}; do
      test -s $out/share/icons/hicolor/''${size}x$size/apps/gogo-gui.png
    done
  '') + ''
    runHook postInstallCheck
  '';

  meta = {
    description =
      if fixture
      then "gogo's desktop GUI on fictional data (fixture build, for testing the window)"
      else "gogo's desktop GUI";
    homepage = "https://github.com/noosxe/gogo";
    # ofl: the embedded Noto Sans and JetBrains Mono.
    license = with lib.licenses; [
      mit
      asl20
      ofl
    ];
    platforms = lib.platforms.linux;
    mainProgram = command;
  };
})
