# Stalwart and Bulwark, on trial

Internal only: reachable over NetBird by administrators, and nothing can leave by mail
(`network.yaml`). Mailu stays the real server.

| What | Where |
|---|---|
| Webmail (Bulwark) | https://webmail-test.kys.dog |
| Admin, JMAP | https://mail-test.kys.dog |
| IMAP / SMTP | `mail-test.kys.dog`, 993 / 465, both TLS |

## Who has mail

Accounts come from Authentik (`proxmox/vms/authentik/mail-directory.nix`). Only members of the
`mail-users` group have a mailbox:

- an administrator sets their address in their attributes, `mailbox: name@example.com`, and any
  others in a `mailAlias` list. Their Authentik email is not used: it can stay a personal address;
- mail programs and webmail sign in with the full address and an **app password**, made in Authentik
  under Settings > Tokens and app passwords. Their normal password is refused.

## First run

1. Apply the Authentik side: `infra update authentik --admin --tfvars proxmox/infrastructure.tfvars`.
2. Once Flux has applied this folder, run `infra mail-setup` (needs `kubectl` and docker). It does
   what the setup wizard would, and is safe to run again.
3. In Authentik, add a person to `mail-users`.
4. They make an app password and sign in at https://webmail-test.kys.dog.

The administrator `admin` uses `recovery_password` from the `stalwart` secret, at
https://mail-test.kys.dog/admin.

After cert-manager renews the certificate, run `infra mail-setup` again: Stalwart does not notice by
itself.

## What to try

- Webmail: send between two test accounts, attachments, search, folders, filters, calendar.
- A desktop and a phone mail program on IMAP and SMTP.
- An import of one real mailbox (below), then compare folder and message counts.

## Importing from Mailu

Tried locally with Stalwart's [Vandelay](https://stalw.art/docs/migration/sources/mailu/): messages,
flags, dates, folders and Sieve scripts arrive, and no one's password is needed.

- Run it as a job inside the cluster, next to Mailu: dovecot takes these logins only from the pod
  network, so a port-forward does not work. The job needs the labels `network.yaml` in `flux/mailu`
  lets through.
- Name the accounts to import. `select --all` also creates mailboxes nobody can reach.
- Aliases must also be in `mailAlias`, or mail to them is refused.
- Contacts and calendars are not covered.

## Moving over, once you are happy

1. List what Mailu does today: accounts, aliases, forwards, wildcard senders, message size limit,
   filters, outgoing relay.
2. Take Mailu's DKIM keys into Stalwart, or publish new DKIM records next to the old ones.
3. Back up the Mailu volumes and database.
4. Import everything once, ahead of time.
5. Short outage: stop Mailu from accepting mail, import again for what is new.
6. In `infrastructure.tfvars`, point the public mail forwards (25, 465, 993, 4190, and 995 if POP3
   is still used) from `10.54.25.30` to `10.54.25.31`, and add 25 to the Service. Remove
   `network.yaml`, then `prod switch router`.
7. Send and receive with an outside address, and check SPF, DKIM and DMARC on what arrives.

**Going back:** point the forwards at `10.54.25.30` again and start Mailu. Mail received by
Stalwart in between must be copied back, so keep Mailu stopped rather than deleted for a few weeks.

Not yet checked: whether Mailu's password hashes can be reused (plan on setting new passwords), and
MX, SPF and PTR need no change only as long as the public address stays the same.
