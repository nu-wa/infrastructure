# Mail: Stalwart and Bulwark

| What | Where |
|---|---|
| Webmail (Bulwark) | https://mail.yannis.codes |
| Change your password | https://jmap.yannis.codes/account |
| Mail apps | `mail.yannis.codes`: IMAP 993, SMTP 465 (587 only from inside); sign in with the full address |
| Admin (NetBird only) | https://mail-test.kys.dog/admin |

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

## Mailu

Stalwart replaced it. `flux/mailu` is kept but no longer applied, and its volumes remain in
Longhorn. Still to remove once nothing needs them: those volumes, the `dkim._domainkey` DNS records,
and the `mailu` and `roundcube` databases.
