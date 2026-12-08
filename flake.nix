{
  description = "Paraph: self-hosted real-time collaborative Markdown editor";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/31ecbaca1bdefa45dffc409f0250bd8039ea0010";
  };

  outputs = { self, nixpkgs }:
    let
      supportedSystems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAllSystems = nixpkgs.lib.genAttrs supportedSystems;
    in
    {
      devShells = forAllSystems (system:
        let
          pkgs = import nixpkgs { inherit system; };
        in
        {
          default = pkgs.mkShell {
            packages = with pkgs; [
              rustc
              cargo
              clippy
              rustfmt
              llvmPackages.lld
              wasm-bindgen-cli
              binaryen
              bun
              nodejs_24
              just
              sqlite
              postgresql
              zstd
              caddy
              pkg-config
            ] ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
              chromium
            ];
          };
        }
      );
    };
}
