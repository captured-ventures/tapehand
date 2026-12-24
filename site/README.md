# tapehand.sh

Files, served by Cloudflare without any code: the first page ([index.html](../brand/install/index.html)), the two scripts in
[install/](../install), and the manual. [build.sh](build.sh) collects them, [_headers](_headers) makes the scripts plain text, and
[check.sh](check.sh) compares what a server sends with what it should.

[manual.py](manual.py) makes the manual out of `docs/*.md`, with [manual.css](manual.css) and the fonts and colours of the first page.
[docs/README.md](../docs/README.md) is its first page and decides which pages there are, in which order. The pages have no scripts and load
only from tapehand.sh. A link that leads nowhere stops the build.

## Trying it

```sh
pip install --require-hashes -r site/requirements.txt      # best in a virtual environment
sh site/build.sh
(cd site && npx wrangler@4.177.0 dev)      # serves it at http://localhost:8787
sh site/check.sh http://localhost:8787     # in another terminal
```

## Publishing it

Nothing is published by merging. After a release, the Release workflow starts the one that publishes (*Site*), so the manual is always the one for
the version people get. The first time:

1. The repository is public and has a release. Without them the install lines can't work.
2. The domain `tapehand.sh` is in the Cloudflare account, with Cloudflare's name servers, and *Always Use HTTPS* is on, under *SSL/TLS*,
   *Edge Certificates*.
3. In that account, make an account API token with two policies: *Workers Scripts: Edit* for the entire account, because Workers belong to
   the account and not to a domain, and *Workers Routes: Edit* for the domain `tapehand.sh`. In this repository's settings, under
   *Secrets and variables*, *Actions*, store it as `CLOUDFLARE_API_TOKEN`, and the account's id as `CLOUDFLARE_ACCOUNT_ID`.
4. `brand/install/index.html` doesn't contain the word "DRAFT". That is how the page says that it isn't finished.

Then, and after a change to the page, the scripts or the looks that shouldn't wait for the next release: *Actions*, *Site*, *Run workflow*, on
`main`. The first page and the scripts come from `main`, the manual from the newest release. Choose `main` for the manual only to correct
something in it, and only if it describes nothing that isn't released. The workflow stops before it publishes if 1 or 4 is missing, and at the
end it compares what tapehand.sh serves.
