# Running the server

The server runs in Docker, as <https://groningen-map.unknownclouds.com>, and is built on the computer that runs it. The files of the map are in a private R2 bucket. The
database with people, claims, versions, feedback and the designs of signs is in the volume `data`, at `/data`.

You need git, Docker with Compose 2, about 4 GB of free disk space, and 1 GB of free memory for building. Running takes far less.

## The bucket

In the Cloudflare dashboard, under R2:

1. Make a bucket. Leave public access off: no `r2.dev` address and no domain.
2. Make an API token with the rights **Object Read & Write**, for **this bucket only**.

It needs no CORS rules: only the server and the editor talk to it, never the web page.

## The first start, and every update

Once, copy `server/.env.example` to `server/.env` and fill it in; it says where each value comes from. Keep it private: `chmod 600 server/.env`. Then, now and for every update:

```sh
./server/update.sh
```

It gets the latest commit, builds, and starts the server again. The old one runs until the build is done; claims and tokens stay. When a setting is missing or wrong, it
shows a line that names it. The key of R2 is only tried when it is used: publish something before you invite people.

Make a backup before an update: a newer server may change the database, and an older one then refuses it.

## An update with a new format of the tiles

The server then converts all tiles by itself, see "Conversion" in [server.md](server.md). Until a tile is done nobody can work on it, so look first whether all of them can be done. In
this order:

1. In `server/`, get the new code and build it, while the old server goes on: `git pull --ff-only && docker compose build`.
2. `docker compose run --rm server check`. It reads all current tiles and changes nothing. It ends with an error when one of them cannot be converted, and says which and why:
   repair those with the old editor first.
3. Make a backup, see below.
4. Publish the release of the editor that knows the new format. Editors update themselves; with the old server it only lets people look.
5. `./server/update.sh`. The conversion starts by itself; the log and the page say how far it is. For 113 tiles it took ten seconds with the files in a folder; with a
   bucket every tile is a download and an upload more.

Editors of before stop working at step 5, with a message to update. They lose nothing: what was not published goes on in the new one, and the claims stay. Between step 4 and 5 nobody
with the new editor can publish, so do not leave long between them.

To go back: stop the server, put the backup of step 3 in its place, and start the old one. All files of before are still in the bucket.

The new editor converts the map on the computer of each person when it first opens it, and an old editor cannot open that. So it first keeps the map as it was, with what was not
published, in `map/before-<number>` of the data folder. To go back there: close the editor, take the `.json` files out of `map/level`, copy all that is in `before-<number>` over
`map`, and start the old editor. What was done after the conversion is then gone. Who does not want to go back may delete the folder; the program never does.

After a change in `.env` alone, `docker compose up -d` in `server/` is enough.

## The address

The server speaks plain HTTP on port 47900, on `127.0.0.1` only. Your proxy does the TLS and must not cache `/api`. For Caddy this is all:

```
groningen-map.unknownclouds.com {
	reverse_proxy 127.0.0.1:47900
}
```

It needs no `encode`: the server compresses the page and its answers itself.

`PUBLIC_URL` is the address that people use. The server believes nothing that a request says about it.

## The first people

Open the address and log in with `OWNER_TOKEN`. That is the admin `owner`. On the page People, add everybody, yourself too. A token is shown once; send it in private. It is
for the editor and for the page.

To replace `OWNER_TOKEN`, change it in `.env` and start again: the old one stops at once.

## Backup

The database is the only record of which file belongs to which version: without it the bucket is a heap of nameless files. Feedback and the designs of
signs are only there. Copy it every day, to another computer. In
`server/`, while it runs:

```sh
docker compose exec -T server groningen-map-server backup - > map-$(date +%F).db
```

Do not copy `map.db` from the volume while the server runs: the newest changes are in a second file beside it.

To put one back; the database that was there moves to a folder `before` in the volume:

```sh
docker compose stop server
docker run --rm -i --user 65532 -v groningen-map_data:/data docker.io/library/busybox \
  sh -c 'mkdir /data/before && mv /data/map.db* /data/before/ && cat > /data/map.db' < map-2026-12-30.db
docker compose start server
```

What was published after that backup is then unknown to the server, and so are designs of signs that were saved after it.
