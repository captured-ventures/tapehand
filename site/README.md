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
2. The domain `tapehand.sh` is in the Cloudflare account, with Cloudflare's name servers.
3. In that account, make an API token from the template *Edit Cloudflare Workers*, limited to that account and to the zone
   `tapehand.sh`. In this repository's settings, under *Secrets and variables*, *Actions*, store it as `CLOUDFLARE_API_TOKEN`, and the
   account's id as `CLOUDFLARE_ACCOUNT_ID`.
4. Take the draft notice out of `brand/install/index.html`, and merge that.

Then, and after every change to the page or the scripts: *Actions*, *Site*, *Run workflow*, on `main`. A new release needs nothing here.
The workflow stops before it publishes if 1 or 4 is missing, and at the end it compares what tapehand.sh serves.
