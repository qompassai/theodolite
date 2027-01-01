# local-theodolite: the programs this skill names, pinned. The comment after each package is the line that names it.
#
# Named by the skill but not supplied here:
#   the theodolite server: an estate server, installed on this estate only (SKILL.md)
{
  description = "local-theodolite: the environment this skill runs in";

  # One nixpkgs revision for every estate skill.
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/efdebbee251d09c87c475cbae68acb32e5dee5ec";

  outputs =
    { nixpkgs, ... }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      shell = pkgs.mkShellNoCC {
        packages = [
          pkgs.bacon # SKILL.md:57
        ];
      };
    in
    {
      devShells.${system}.default = shell;

      # Fails unless every program above resolves.
      checks.${system}.default =
        pkgs.runCommandLocal "local-theodolite-tools" { inherit (shell) nativeBuildInputs; }
          ''
            for tool in bacon; do command -v "$tool" || exit 1; done
            touch "$out"
          '';
    };
}
