# tapehand.sh

Three files, served by Cloudflare without any code: the page ([index.html](../brand/install/index.html)) and the two scripts in
[install/](../install). [build.sh](build.sh) collects them, [_headers](_headers) makes the scripts plain text, and
[check.sh](check.sh) compares what a server sends with what it should.

## Trying it

```sh
sh site/build.sh
(cd site && npx wrangler@4.177.0 dev)      # serves it at http://localhost:8787
sh site/check.sh http://localhost:8787     # in another terminal
```

## Publishing it

Nothing is published by merging. The first time:

1. The repository is public and has a release. Without them the install lines can't work.
2. The domain `tapehand.sh` is in the Cloudflare account, with Cloudflare's name servers, and *Always Use HTTPS* is on, under *SSL/TLS*,
   *Edge Certificates*.
3. In that account, make an account API token with two policies: *Workers Scripts: Edit* for the entire account, because Workers belong to
   the account and not to a domain, and *Workers Routes: Edit* for the domain `tapehand.sh`. In this repository's settings, under
   *Secrets and variables*, *Actions*, store it as `CLOUDFLARE_API_TOKEN`, and the account's id as `CLOUDFLARE_ACCOUNT_ID`.
4. `brand/install/index.html` doesn't contain the word "DRAFT". That is how the page says that it isn't finished.

Then, and after every change to the page or the scripts: *Actions*, *Site*, *Run workflow*, on `main`. A new release needs nothing here.
The workflow stops before it publishes if 1 or 4 is missing, and at the end it compares what tapehand.sh serves.
