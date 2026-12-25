# Lab only: Garage with the config from the VM's SOPS file, one storage node in the lab zone.
set -e
install -d -m 0750 /var/lib/garage/meta /var/lib/garage/data
install -d -m 0750 /var/lib/infrastructure
install -m 0600 /dev/null /var/lib/infrastructure/garage-start-approved
systemctl start compose-garage
# Wait for the container, then give the node a storage role once (Garage stores nothing without one).
for i in $(seq 30); do docker exec garage /garage status >/dev/null 2>&1 && break; sleep 2; done
if docker exec garage /garage status 2>/dev/null | grep -q "NO ROLE ASSIGNED"; then
  id=$(docker exec garage /garage status 2>/dev/null | awk '/^[0-9a-f]{16}/{print $1; exit}')
  docker exec garage /garage layout assign -z lab -c 10G "$id" >/dev/null
  version=$(docker exec garage /garage layout show 2>/dev/null | grep -o 'Current cluster layout version: [0-9]*' | grep -o '[0-9]*$' || echo 0)
  docker exec garage /garage layout apply --version $((version + 1)) >/dev/null
fi
