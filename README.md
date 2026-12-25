# Plainstats

Lightweight self-hosted analytics for apps and games. One Rust binary, one SQLite file.

Plainstats accepts events in the format of the [TelemetryDeck ingest API v3](https://docs.telemetrydeck.com/ingest/v3/), so it works with TelemetryDeck SDKs that use this version and support a custom server, such as [telemetrydeck-godot](https://github.com/enotcode/telemetrydeck-godot).

**Status:** early development. It shows users, sessions and new installs per day, the most common app versions, platforms and devices, how often each event was sent and with which parameters, and events live as they arrive. See the [changelog](CHANGELOG.md) for what is new.

## Run it

Requires [Rust](https://rustup.rs).

```sh
cp .env.example .env # then set a password in it
cargo run --release
```

Open http://127.0.0.1:8080 and log in with the user name and password from `.env`. Under **My apps**, add an app with a name and a namespace such as `com.example`. Its page shows the keys to copy into your SDK: app ID, namespace and base URL. It also shows when the last event arrived, and what to check if none do.

## Run it on a server

By default, the container opens no ports on the server, so it cannot be in conflict with anything. It listens on port 8080 inside its Docker network.

### With a hosting panel

If your server has a panel that builds apps from a Git repository and takes care of domains, create an app from this repository, built with its `Dockerfile`. Then set:

1. **Volume:** mounted at `/data`. The database is stored there. Without a volume, Plainstats does not start, because the next deployment would delete all data.
2. **Environment:** `PLAINSTATS_USER` and `PLAINSTATS_PASSWORD`
3. **Domain:** yours, with the container port `8080`

Before you connect your apps, add one under **My apps** and deploy again. If it is still there, updates keep your data.

### With Docker Compose

```sh
git clone https://github.com/enotcode/plainstats.git
cd plainstats
cp .env.example .env # then set a password in it
docker compose up -d --build
```

Who takes care of the domain and HTTPS?

| On your server | In `.env` |
|---|---|
| A proxy in Docker, such as Traefik | Nothing. Connect it to the network `plainstats_default` and forward to `plainstats:8080` |
| A proxy outside of Docker, such as nginx | `COMPOSE_FILE` with `compose.port.yaml`, and `PLAINSTATS_PORT` |
| Nothing on the ports 80 and 443 | `COMPOSE_FILE` with `compose.https.yaml`, and `PLAINSTATS_DOMAIN`. This adds [Caddy](https://caddyserver.com), which gets a certificate by itself |

See [Set up the proxy](#set-up-the-proxy) for what your own proxy has to do. Caddy from `compose.https.yaml` needs no more settings.

Update with `git pull` and the same command. The database is in the volume `plainstats_data`.

### Set up the proxy

Whichever proxy you use, it should:

- **Use HTTPS** for the domain. Otherwise the password is sent unencrypted.
- **Keep the `Host` header and set `X-Forwarded-Proto`.** Otherwise the dashboard may reject changes or show a wrong base URL.
- **Add the address of the client at the end of `X-Forwarded-For`.** Plainstats limits requests per address. Without this header, all devices share the limits, and anyone who tries wrong passwords can keep you from logging in.
- **Accept requests of up to 32 MB.**
- **Not redirect `/v3/`,** for example from HTTP to HTTPS: SDKs may lose events. Use the `https://` address in your apps.

Caddy and Traefik send these headers by default. For Caddy, this is enough:

```
stats.example.com {
	reverse_proxy 127.0.0.1:18080
}
```

nginx needs them in its settings. Here, `18080` is your `PLAINSTATS_PORT`:

```nginx
server {
    listen 443 ssl;
    server_name stats.example.com;
    ssl_certificate     /etc/letsencrypt/live/stats.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/stats.example.com/privkey.pem;

    client_max_body_size 32m;

    location / {
        proxy_pass http://127.0.0.1:18080;
        proxy_set_header Host $http_host;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    }
}
```

Plainstats only believes `X-Forwarded-For` if the request comes from a private address, such as the same server or a Docker network, and only its last entry: clients can write the others themselves. So:

- Do not make the port of Plainstats itself reachable from the internet.
- If there is a CDN such as Cloudflare in front of your proxy, the last entry is the address of the CDN, which many devices share. Let the proxy take the address of the client from the CDN, in nginx with [`set_real_ip_from` and `real_ip_header`](https://nginx.org/en/docs/http/ngx_http_realip_module.html), and only from the addresses of the CDN.

### Limits

- **Events:** each address can send 600 batches per minute. More are answered with status 503 and `Retry-After`, as when the server is busy, so SDKs can send them again later. Many devices can share an address, for example in a mobile network: if you have very many users, raise `PLAINSTATS_RATE_LIMIT`.
- **Login:** after 10 wrong passwords, an address can try one more per minute. Until then, the right one is refused too. Restarting Plainstats resets this.

IPv6 addresses count per /64 network. The addresses are only kept in memory. This does not stop an attack from very many addresses: for that, use the protection of your hosting provider or a CDN.

### Backups

Plainstats makes a backup every day and keeps the last 7. Under **Backups**, you can change that or turn it off, make one at once, and download them. They are in the directory `backups` next to the database, so each one needs as much space as the database. If the disk is too full, the page says so.

This protects from mistakes and failed updates, but not from losing the server or its volume: [keep some on a different computer](#keep-backups-outside-of-the-server).

#### Check and restore

Every backup is checked for damage when it is made. On the page, **Check** does that again and shows what is in it, and **Restore** goes back to it. The server keeps running, and you stay logged in. Before anything is replaced, the backup is checked and the current database is saved as a new backup, so you can undo it. For a while, this needs free space for the database and twice the backup.

To use a file from another computer, for example on a new server, add it under **Use a downloaded backup**. It is kept until you delete it. Your proxy has to accept requests of its size. If it does not, use the command line.

The same works there, also while the server runs. With `-` instead of a file, backups are written to the output and read from the input:

```sh
docker compose exec -T plainstats /plainstats backup - > backup.db
docker compose exec -T plainstats /plainstats check - < backup.db
docker compose exec -T plainstats /plainstats restore - < backup.db
```

Without Docker, use `plainstats backup backup.db`, `plainstats check backup.db` and `plainstats restore backup.db`.

If the current database is damaged, it cannot be saved, so nothing is restored. Then stop the server, move `plainstats.db`, `plainstats.db-wal` and `plainstats.db-shm` to a different directory, start it again and restore the backup.

#### Keep backups outside of the server

Let another computer get them, so the server needs no access to it. This makes a backup on the server over SSH and saves it with the date. An incomplete one does not replace anything:

```sh
#!/bin/sh
set -e
cd ~/plainstats-backups
ssh me@stats.example.com 'cd plainstats && docker compose exec -T plainstats /plainstats backup -' > unfinished.db
mv unfinished.db "plainstats-$(date -u +%Y-%m-%d-%H%M%S).db"
```

Run it every day, for example with cron. It does not delete old ones. With names like these, an uploaded backup keeps its date.

## Settings

Set them in the file `.env` in the directory you start Plainstats from, or as environment variables, which take precedence.

| Variable | Default | |
|---|---|---|
| `PLAINSTATS_USER` | `admin` | User name for the dashboard |
| `PLAINSTATS_PASSWORD` | | Password for the dashboard, required |
| `PLAINSTATS_ADDRESS` | `127.0.0.1:8080` | Address and port to listen on |
| `PLAINSTATS_DATABASE` | `plainstats.db` | Path of the SQLite file |
| `PLAINSTATS_RATE_LIMIT` | `600` | Batches of events per minute that one address can send, `0` for no limit |

## Before you put it on the internet

- [Set up the proxy](#set-up-the-proxy) with HTTPS and the headers it needs.
- Use a long random password. The [login is limited](#limits), but only per address.
- The protocol has no authentication, so everyone who knows the address and the keys of an app can send events. The keys are part of every released app. The [limit per address](#limits) slows this down, but does not prevent it.

## Good to know

- Events are only accepted from apps you have added. They are recognized by their app ID. Others are answered with status 404, for which SDKs may drop the events.
- The namespace of an app groups it with others in the dashboard. You can change it at any time: events from released versions with the old one are still accepted.
- If the store page of an app is in the App Store or Google Play, the server gets the icon from there. It does not connect to other servers.
- A login lasts 30 days. Changing the user name or password ends all of them.
- Deleting an app deletes its events too. With millions of them, this takes some minutes in the background.
- A million events take around 2 GB, depending on their parameters. With 5 million, the overview of a year takes a few seconds. Only the breakdown of a frequent event over a long period can take a minute or more: it reads all of these events from the disk.
- A batch that is sent twice is stored once.
- Days are in UTC, by the clock of the device.
- New installs are counted from the event `TelemetryDeck.Acquisition.newInstallDetected`. If you add an SDK to an app that is already released, existing users look new once.
- Test events are never mixed into the overview: switch the mode to see them.
- User identifiers are hashed again with a random salt. The salt is in the database: if you lose the file, returning users look new.
- Plainstats does not store IP addresses. It only keeps them in memory for the [limits](#limits), but your proxy may log them.
- Requests may be up to 32 MB. If your proxy has a lower limit, raise it. Larger ones are answered with status 413, for which SDKs may drop the events.

## Development

```sh
cargo test
npm install && npm run css # only after changing templates/ or styles/
```

## Disclaimer

This project is not affiliated with [TelemetryDeck](https://github.com/TelemetryDeck). It includes [htmx](https://htmx.org), licensed under the Zero-Clause BSD license, and [uPlot](https://github.com/leeoniya/uPlot), licensed under the [MIT license](assets/uplot.LICENSE).

## License

[MIT](LICENSE)
