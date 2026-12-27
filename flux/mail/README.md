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

## The switch from Mailu

Do this in one sitting, and only push the switch after the copy.

1. Rehearse while Mailu still runs: `infra mail-copy`. It only reads from Mailu.
2. Stop what comes in: `kubectl -n mailu scale deploy mailu-mailu-front --replicas=0`. Senders retry
   for days. Check nothing waits to be delivered
   (`kubectl -n mailu exec deploy/mailu-mailu-postfix -- postqueue -p`), then scale
   `mailu-mailu-postfix` to 0 too.
3. `infra mail-copy` again: it saves the mail volume here and copies what is new.
4. `infra backup-pull`, for Mailu's and Stalwart's databases.
5. Commit and push the switch (`flux/`). Stalwart takes Mailu's address, webmail its name.
6. Send and receive with an outside address, then check what `infra mail-dns` says.

To go back before the push: scale front and postfix to 1.

Afterwards, once it has proven itself: remove `flux/mailu` (its volumes go with it, so take a last
copy first), the `dkim._domainkey` records, and `mailu` from the database VM.

Not carried over: passwords, webmail contacts and sender names.
