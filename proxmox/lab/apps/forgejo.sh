# Lab only: Forgejo, using the database VM. Its secrets come from its SOPS file.
set -e
install -d -m 0750 -o 1000 -g 1000 /srv/containers/forgejo/forge/data
install -d -m 0750 /var/lib/infrastructure
install -m 0600 /dev/null /var/lib/infrastructure/forgejo-start-approved
systemctl start compose-forgejo
