# Linux assets of gogo-gui

- `gogo-gui.desktop`, `gogo-gui.svg`: the desktop entry and the icon, installed by
  `nix/gui.nix`.
- `gogo-gui-window.png`: the 64 px icon the app sets on its own window (X11 and Windows
  only; Wayland and macOS take the entry's and the bundle's). It is the SVG rendered by
  librsvg at the pinned nixpkgs revision of `flake.nix`:

  ```sh
  nix shell github:NixOS/nixpkgs/<rev from flake.nix>#librsvg -c \
    rsvg-convert -w 64 -h 64 -o gogo-gui-window.png gogo-gui.svg
  ```

  Render it again whenever the SVG changes.
