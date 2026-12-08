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
          pythonEnv = pkgs.python312.withPackages (ps: with ps; [
            pygobject3
            pycairo
            pyyaml
          ]);
          rustBinaries = pkgs.rustPlatform.buildRustPackage {
            pname = "asusius-bin";
            version = "0.4.0";
            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;
            meta.mainProgram = "asusius";
          };
        in
        {
          default = pkgs.python312Packages.buildPythonApplication {
            pname = "asusius";
            version = "0.4.0";
            pyproject = true;
            src = ./.;

            nativeBuildInputs = with pkgs; [
              python312Packages.setuptools
              wrapGAppsHook4
              gobject-introspection
              glib
            ];

            propagatedBuildInputs = [
              pythonEnv
            ] ++ (with pkgs; [
              gtk4
              libadwaita
            ]);

            postInstall = ''
              install -Dm0755 ${rustBinaries}/bin/asusius $out/bin/asusius
              install -Dm0755 ${rustBinaries}/bin/asusiusd $out/bin/asusiusd
              install -Dm0755 ${rustBinaries}/bin/asusius-helper $out/libexec/asusius-helper
              install -Dm0644 packaging/polkit/io.github.hamzagouda.asusius.policy \
                $out/share/polkit-1/actions/io.github.hamzagouda.asusius.policy
              install -Dm0644 data/Asusius.desktop \
                $out/share/applications/io.github.hamzagouda.Asusius.desktop
              install -Dm0644 data/Asusius.metainfo.xml \
                $out/share/metainfo/io.github.hamzagouda.Asusius.metainfo.xml
              install -Dm0644 data/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius.svg \
                $out/share/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius.svg
              install -Dm0644 data/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg \
                $out/share/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg
              install -Dm0644 data/systemd/asusiusd.service \
                $out/lib/systemd/user/asusiusd.service
              install -Dm0644 data/quirks/models.json \
                $out/share/asusius/quirks/models.json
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
