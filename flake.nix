{
  description = "Asusius - Control centre, daemon, CLI, and MCP server for ASUS TUF and ROG laptops";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      supportedSystems = [ "x86_64-linux" "aarch64-linux" ];
      forAllSystems = nixpkgs.lib.genAttrs supportedSystems;
    in
    {
      packages = forAllSystems (system:
        let
          pkgs = import nixpkgs { inherit system; };
        in
        {
          default = pkgs.rustPlatform.buildRustPackage {
            pname = "asusius";
            version = "1.8.0";
            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;
            ASUSIUS_HELPER_BIN = "${placeholder "out"}/libexec/asusius-helper";

            nativeBuildInputs = with pkgs; [
              pkg-config
              wrapGAppsHook4
              glib
            ];

            buildInputs = with pkgs; [
              gtk4
              libadwaita
              cairo
              pango
            ];

            postInstall = ''
              mkdir -p $out/libexec
              mv $out/bin/asusius-helper $out/libexec/asusius-helper
              chmod 0755 $out/libexec/asusius-helper
              ln -s asusius $out/bin/asusius-mcp
              install -Dm0644 packaging/polkit/io.github.hamzagouda.asusius.policy \
                $out/share/polkit-1/actions/io.github.hamzagouda.asusius.policy
              sed -i "s|/usr/libexec/asusius-helper|$out/libexec/asusius-helper|g" \
                $out/share/polkit-1/actions/io.github.hamzagouda.asusius.policy
              install -Dm0644 data/Asusius.desktop \
                $out/share/applications/io.github.hamzagouda.Asusius.desktop
              install -Dm0644 data/Asusius.metainfo.xml \
                $out/share/metainfo/io.github.hamzagouda.Asusius.metainfo.xml
              install -Dm0644 data/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius.svg \
                $out/share/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius.svg
              install -Dm0644 data/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg \
                $out/share/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg
              install -d $out/share/icons/hicolor/scalable/actions
              install -m0644 data/icons/hicolor/scalable/actions/asusius-*-symbolic.svg \
                $out/share/icons/hicolor/scalable/actions/
              install -Dm0644 data/systemd/asusiusd.service \
                $out/lib/systemd/user/asusiusd.service
              sed -i "s|ExecStart=/usr/bin/env asusiusd|ExecStart=$out/bin/asusiusd|g" \
                $out/lib/systemd/user/asusiusd.service
              install -Dm0644 data/quirks/models.json \
                $out/share/asusius/quirks/models.json
              install -Dm0644 packaging/udev/99-asusius.rules \
                $out/lib/udev/rules.d/99-asusius.rules
              install -Dm0644 packaging/sysusers/asusius.conf \
                $out/lib/sysusers.d/asusius.conf
              mkdir -p $out/share/gnome-shell/extensions/asusius-quick@hamza-gouda
              cp -r extension/asusius-quick@hamza-gouda/. \
                $out/share/gnome-shell/extensions/asusius-quick@hamza-gouda/
              glib-compile-schemas \
                $out/share/gnome-shell/extensions/asusius-quick@hamza-gouda/schemas
            '';

            meta = with pkgs.lib; {
              description = "Fans, power, graphics and lighting for ASUS laptops";
              homepage = "https://github.com/hamza-gouda1/asusius";
              license = licenses.gpl3Plus;
              platforms = platforms.linux;
              mainProgram = "asusius-gui";
            };
          };
        });
    };
}
