{ config, ... }:
{
  imports = [ ../../nix/image.nix ];
  system.build.routerImage = config.system.build.vmImage;
}
