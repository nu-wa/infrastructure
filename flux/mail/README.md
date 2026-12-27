# Mail: Stalwart and Bulwark

Replaces Mailu. **Not receiving mail yet**: reachable over NetBird by administrators only, and
nothing can leave by mail (`network.yaml`). Mailu stays the real server until the switch below.

| What | Where, until the switch |
|---|---|
| Webmail (Bulwark) | https://webmail-test.kys.dog |
| Admin, account settings | https://mail-test.kys.dog/admin, `/account` |
| IMAP / SMTP | `mail-test.kys.dog`, 993 / 465 |

Accounts are Stalwart's own, not Authentik's. Everything is in the `stalwart` database on the
PostgreSQL server, so its nightly dumps are the backup. `infra backup-pull` takes a fresh dump of
every database and copies it to this machine; a nightly copy elsewhere needs
`database.offsite_repository` (`proxmox/docs/operations.md`). Every message is scanned by ClamAV.

## Setting it up

1. Create the database: `infra update database`.
2. Once Flux has applied this folder: `infra mail-setup`. It creates the domains, DKIM keys and the
   accounts listed in `proxmox/mail-accounts.json` (not in git):

   ```json
   {"accounts": ["someone@example.com"], "aliases": {"other@example.com": "someone@example.com"}}
   ```

   A new account gets the password next to its address in
   `~/.config/infrastructure/mail-passwords.txt` (one `address password` per line), or a random one
   that is written there. Changing the file later changes nothing: each person uses `/account`.
3. `infra mail-dns` shows the records to publish and what differs from what is live. The reverse DNS
   of the mail address is set at Hetzner.

## The switch from Mailu, in order

1. Stop Mailu's incoming side (front and postfix), keep dovecot. Senders retry for days.
2. Back up Mailu's mail volume and databases.
3. Copy the mail with [Vandelay](https://stalw.art/docs/migration/sources/mailu/), from a job inside
   the cluster: dovecot takes these logins from the pod network only.
4. Give Stalwart Mailu's address and port 25, open outgoing mail, put webmail on Mailu's name, and
   publish the DNS records.
5. Test sending and receiving, give the apps that send mail their new passwords, then shut Mailu
   down and keep its volumes.

Not carried over: passwords, webmail contacts and sender names.
