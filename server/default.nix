{ pkgs }:

pkgs.mkCranePackage {
  src = ./.;
  pname = "dadboard-server";
  extraFiles = [ ./src/family_ui.html ];
}
