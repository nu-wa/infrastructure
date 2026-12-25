let
  infra = builtins.fromJSON (builtins.readFile ../../generated/configuration.json);
in
{
  image = infra.authentik.image;

  encryptedSecretsFile = if infra.secrets.authentik.encrypted_file == null then null
    else ../../. + "/${infra.secrets.authentik.encrypted_file}";

  restoreApprovalFile = infra.authentik.restore_approval_file;
}
