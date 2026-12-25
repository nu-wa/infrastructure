# Lab only: Harbor. Its passwords come from the VM's SOPS file and its unit runs Harbor's prepare step.
set -e
D=/var/local/docker/harbor
install -d -m 0750 $D $D/data /var/log/harbor
install -d -m 0750 -o 1001 -g 1001 /var/local/docker/harbor-db-redis/data/redis
install -d -m 0750 /var/lib/infrastructure
install -m 0600 /dev/null /var/lib/infrastructure/harbor-start-approved
systemctl start compose-harbor
