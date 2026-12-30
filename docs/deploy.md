# Running the server

The server runs in Docker, as <https://groningen-map.unknownclouds.com>, and is built on the computer that runs it. The files of the map are in a private R2 bucket. The
database with people, claims and versions is in the volume `data`, at `/data`.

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

The database is the only record of which file belongs to which version: without it the bucket is a heap of nameless files. Copy it every day, to another computer. In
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

What was published after that backup is then unknown to the server.
