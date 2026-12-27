# Security

## Reporting a problem

Please report vulnerabilities privately through
[GitHub's security advisories](https://github.com/StephenFluin/ministodon/security/advisories/new),
not in a public issue. This is a small project maintained in spare time; expect an answer
within a couple of weeks.

## What is protected, and how

- **Passwords** are stored as Argon2id hashes. Five wrong tries from one client address lock
  that address out of that account for 15 minutes. The count is kept in memory.
- **Google sign-in** is off unless configured. It uses the authorization-code flow with a
  state value bound to the browser by cookie, accepts only emails Google reports as
  verified, and only signs in to accounts an operator linked to that email beforehand.
- **Admin actions** need an account flagged as admin and are written to the service log.
  The admin API never returns private keys, password hashes or existing tokens.
- **Sign-in tokens** are 256 random bits. Only their SHA-256 hash is stored. Web sign-ins
  lapse after 90 days; tokens made on the command line last until revoked.
- **The web app** keeps its token in the browser's local storage and sends it as a bearer
  header, so cross-site request forgery does not apply. The page is served with a
  Content-Security-Policy that allows only the app's own scripts. Post HTML is produced by
  the server from escaped text.
- **Incoming activities** must carry a valid HTTP signature from the actor they claim to
  come from, covering the request target, host, date and body digest, within 12 hours.
- **Outgoing fetches** go only to HTTPS on port 443 at public domain names, to keep
  federation from being used to reach the server's own network.
- **Uploads** are identified by their content, not the name or type the client sends, and
  only images and MP4 are accepted.
- **The service** runs as its own user with a read-only view of the system.

## What to know

- The database holds every account's private key in plain form. Protect it and its backups
  like passwords.
- All posts are public. There is no private or followers-only posting.
- There is no moderation: no blocking of accounts or servers, and follows are accepted
  automatically.
- It has not had an independent security review.
