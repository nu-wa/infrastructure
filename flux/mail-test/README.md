# Stalwart and Bulwark, on trial

Internal only: reachable over NetBird by administrators, and nothing can leave by mail
(`network.yaml`). Mailu stays the real server.

| What | Where |
|---|---|
| Webmail (Bulwark) | https://webmail-test.kys.dog |
| Admin, JMAP | https://mail-test.kys.dog |
| IMAP / SMTP | `mail-test.kys.dog`, 993 / 465, both TLS |

## First run

1. The temporary administrator password is printed once:
   `kubectl -n mail-test logs deploy/stalwart | less` (look for "bootstrap").
2. `kubectl -n mail-test port-forward deploy/stalwart 8080`, open http://localhost:8080/admin.
3. In the wizard: hostname `mail-test.kys.dog`, your real mail domain (so addresses match later),
   storage RocksDB under `/var/lib/stalwart/`. Leave ACME and DNS providers out: the certificate
   comes from cert-manager.
4. `kubectl -n mail-test rollout restart deploy/stalwart`, open https://mail-test.kys.dog/admin and
   accept the temporary certificate.
5. Add a certificate, both parts of type *File*: `/certificate/tls.crt` and `/certificate/tls.key`.
   Make it the default.
6. Settings > Network > HTTP > Security: turn on **Permissive CORS policy** (webmail is on another
   name). Restart as in step 4.
7. Create a test account and sign in to the webmail.

Stalwart reads the certificate at start: restart it after cert-manager renews it.

## What to try

- Webmail: send between two test accounts, attachments, search, folders, filters, calendar.
- A desktop and a phone mail program on IMAP and SMTP.
- An import of one real mailbox (below), then compare folder and message counts.

## Importing from Mailu

Stalwart's own tool, [Vandelay](https://stalw.art/docs/migration/), copies over IMAP and
ManageSieve. It only reads from Mailu, and it can run again later to pick up new mail. It takes a
CSV with the header `address,target,kind,login,password,aliases`. Keep that file outside this
repository: it holds passwords. Check the options with `vandelay migrate source --help`.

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
