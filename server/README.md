# The server

Knows the people, the claims, the versions of all tiles and the designs of signs, and gives out addresses for the files in the bucket. [docs/server.md](../docs/server.md) has the rules and the API,
[docs/deploy.md](../docs/deploy.md) how to run it for real. Its page is in `web/` and becomes part of the program.

## Trying it out

You need Rust and Node 22.12 or newer. Without the settings for R2 it keeps the files in its data folder:

```sh
(cd web && npm ci && npm run build)
cargo build -p server
DATA_DIR=/tmp/map OWNER_TOKEN=gme_only-for-trying-it-out-on-this-computer target/debug/groningen-map-server
```

Open <http://127.0.0.1:47900> and log in with that token. The page is put in the program when that is built; without `web/dist` the server says how to make it.

To work on the page, leave the server running and start `npm run dev` in `web/`: that has the page with every change at once, and sends the rest to port 47900.

## Testing

```sh
cargo clippy -p server --all-targets && cargo test -p server
cd web && npm run check
```

The tests use a folder, and a small stand-in for R2 that checks signatures, sizes and checksums. They never go online.

## Settings

All come from the environment. An empty one counts as not filled in.

| Name | |
|---|---|
| `OWNER_TOKEN` | Required, at least 32 characters. Who has it is the admin `owner` |
| `PUBLIC_URL` | How people reach the server. Required when it listens on all addresses, as in the image |
| `DATA_DIR` | Required; `/data` in the image. The folder of the database, and of the files without R2 |
| `LISTEN` | `127.0.0.1:47900`; `0.0.0.0:47900` in the image |
| `R2_ACCOUNT_ID`, `R2_BUCKET`, `R2_ACCESS_KEY_ID`, `R2_SECRET_ACCESS_KEY` | All four or none. When one of them exists but is empty, the server does not start |
| `R2_ENDPOINT` | Only for a bucket with a jurisdiction, or another storage that speaks S3 |

## Commands

- `groningen-map-server`: serves until SIGTERM or SIGINT. Downloads that are going on get 5 seconds to finish.
- `groningen-map-server health`: ends with 0 when the server on this computer works. The image uses it as its health check.
- `groningen-map-server backup <file>`: copies the database, also while the server runs. `-` writes it to the standard output.
- `groningen-map-server check`: reads all current tiles and says whether they can be converted to the current format, and what of them gets lost. Changes nothing, also beside a
  server that runs, and ends with an error when one cannot.

Without R2 the files are in `DATA_DIR/blobs`. Copy that folder after the database, not before it: files never change, so all that the database names are then there.

## What happens by itself

- Claims end one hour after the last work of their owner.
- A file that was announced but not published is deleted after 7 days. Files of versions are never deleted.
- Designs of signs that come with a newer server are added when it starts. One that is there already is never touched.
- Tiles in a format of before are converted when the server starts, see "Conversion" in [docs/server.md](../docs/server.md).

## Moving the files

The database remembers where the files are, and the server does not start when the settings say something else: every version would point to nothing. To move them:

1. Stop the server and make a backup.
2. Copy all files. In a bucket their names are `blobs/<sha256>`; in a folder `DATA_DIR/blobs/<first two characters>/<sha256>`.
3. Say where they are now, with the text that the server gave as "but the settings say":

   ```sh
   sqlite3 map.db "UPDATE settings SET value = 'r2 https://<account id>.r2.cloudflarestorage.com/<bucket>' WHERE name = 'storage'"
   ```

4. Start it with the new settings.
