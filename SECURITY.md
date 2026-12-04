# Security

Report a vulnerability privately through GitHub: the **Security** tab of this repository, then **Report a
vulnerability**. Please don't open a public issue for one.

In scope:

- a namespace's bytes that make a reader in this repository crash, hang, allocate without bound, or return data
  other than what was written, instead of refusing them;
- `python -m mvs serve` (the Postgres-wire endpoint) letting a client read or change anything beyond the
  namespace it serves, or connect without the password it was given;
- the spec stating something that would make a conforming reader do any of the above.

Every reader treats a namespace as untrusted input. A reader refuses bytes it cannot verify, with an error, and
never guesses. The broken namespaces in [`conformance/invalid/`](conformance/invalid/) are the cases already
covered. A report that adds one is especially welcome.
