# Plainstats

Lightweight self-hosted analytics for apps and games. One Rust binary, one SQLite file.

Plainstats accepts events in the format of the [TelemetryDeck ingest API v3](https://docs.telemetrydeck.com/ingest/v3/), so it works with TelemetryDeck SDKs that use this version and support a custom server, such as [telemetrydeck-godot](https://github.com/enotcode/telemetrydeck-godot).

**Status:** early development. It shows users, sessions and new installs per day, weekly and monthly active users, the most common app versions, platforms and devices, how many new users come back, how often each event was sent and with which parameters, which errors apps report, and events live as they arrive. See the [changelog](CHANGELOG.md) for what is new.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/overview-dark.png">
  <img src="docs/overview-light.png" alt="The overview: weekly and monthly active users, and users, sessions and new installs per day in the last 30 days, with example data">
</picture>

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

See [Set up the proxy](#set-up-the-proxy) for what your own proxy has to do.

`compose.https.yaml` enables IPv6 on the Compose network so Docker can forward IPv6 connections to Caddy over IPv6. If you are updating an existing Caddy setup, run `docker compose down` before starting it again with `docker compose up -d --build` so Compose can recreate the network.

If the domain has an AAAA record, check from an external IPv6 client that Caddy sees the client's address. Some Docker environments still forward connections from a shared gateway address. Clients behind that gateway share Plainstats' limits. If that happens, use a [proxy on the host](#set-up-the-proxy) with `compose.port.yaml` so it can see the client address directly.

The database is in the volume `plainstats_data`. See [Update](#update) for how to get a new version.

### Set up the proxy

Whichever proxy you use, it should:

- **Use HTTPS** for the domain. Otherwise the password and the token for agents are sent unencrypted.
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
- **Agents:** the same goes for wrong [tokens](#ask-an-agent-mcp), counted separately from passwords. They are answered with status 429.

IPv6 addresses count per /64 network. The addresses are only kept in memory. This does not stop an attack from very many addresses: for that, use the protection of your hosting provider or a CDN.

### Update

If there is a new version, a dot appears on the **About** button in the header, and **About** links to its release page. Plainstats does not update itself.

1. Read the [changelog](CHANGELOG.md) from your version on: it says if you have to change something. Since 0.2.1, **About** in the header shows your version.
2. Make a backup under **Settings → Backups** and download it. The daily one can be almost a day old.
3. Install the new version. With a hosting panel, deploy again. With Docker Compose:

   ```sh
   git pull
   docker compose up -d --build
   ```

   Without Docker, run `git pull`, stop the server and start it again with `cargo run --release`.

The branch `main` has the latest release. You can skip versions: the database is updated by itself at the first start. With a large one, this can take a while, and Plainstats does not answer until it is done. SDKs that keep their events send them again later.

#### Go back to an older version

The database of a newer version is not made for older ones, so go back together with the backup from before the update. Events that arrived after it are not in it. With Docker Compose, for example back to 0.2.1, with the backup as `before-update.db`:

```sh
git checkout v0.2.1
docker compose build
docker compose stop plainstats
docker run --rm -v plainstats_data:/data alpine sh -c 'mkdir /data/newer && mv /data/plainstats.db* /data/newer/'
docker compose run --rm -T plainstats restore - < before-update.db
docker compose up -d
```

Restore before you start the server, as here: with an empty database, it does not know your apps, and SDKs may drop their events. The database of the newer version stays in `/data/newer` until you delete it. This works with 0.2.1 and later, because older versions have no `restore`.

To update again later, run `git checkout main` first.

### Backups

Plainstats makes a backup every day and keeps the last 7. Under **Settings → Backups**, you can change that or turn it off, make one at once, and download them. They are in the directory `backups` next to the database, so each one needs as much space as the database. If the disk is too full, the page says so.

For a database with another filename, backups are stored next to it in a directory named after the database with `.backups` appended. Older versions used the shared `backups` directory for every database. Those files stay there and can be imported using **Use a downloaded backup**.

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
| `PLAINSTATS_NOTIFICATIONS` | `false` | Show **Settings → Notifications** and enable [Telegram summaries](#telegram-summaries) |
| `PLAINSTATS_UPDATE_CHECK` | `true` | Ask GitHub every day whether there is a new version, `false` to turn it off |

### Telegram summaries

Set `PLAINSTATS_NOTIFICATIONS=true` and restart Plainstats. With Docker Compose, run `docker compose up -d` to apply the change.

1. Open [@BotFather](https://t.me/BotFather) in Telegram, send `/newbot` and follow the prompts. Use a dedicated bot and paste its token into **Settings → Notifications**.
2. Start a conversation with your bot or add it to a group and send it a command. Click **Find chat**, which discards older pending bot updates. Check the suggested ID carefully, since anyone can message a public bot. You can also enter the numeric chat ID yourself, including the minus sign for a group.
3. Click **Send test message** and check that it arrived in the intended chat, then **Connect**.
4. Choose a fixed UTC offset, enable daily or weekly delivery or both, and **Save schedule**. Adjust the offset yourself when daylight saving time changes.

Each report covers the last one or seven complete UTC days at the scheduled time. It compares production users, sessions and new installs with the previous period for each app. The chart sums daily user counts across apps. Weekly reports also show active users over 7 and 30 days. Long reports are split into several messages.

After downtime the server sends only the latest missed report for each schedule. Delivery errors appear in **Settings → Notifications** and are retried after five minutes. If Telegram accepted a message but the server lost the confirmation, a retry may deliver it twice.

To use another bot or chat, open the settings with the gear button. The current connection works until the new one is saved, and the schedules stay on.

**Keep backups private.** The database contains the token once the bot is connected. **Disconnect and remove token** stops delivery and clears the current settings. Restoring an older backup can restore the token and schedules. Revoke the token with @BotFather if needed.

### Ask an agent (MCP)

Agents such as Claude Code can read the statistics and answer questions like "How was the last week for all apps?" or "Is retention better since version 1.4?". The server has an [MCP](https://modelcontextprotocol.io) endpoint for this at `/mcp`, so there is nothing else to install.

1. Open **Settings → MCP** and click **Create token**. The token is shown only once.
2. Copy the command for Claude Code from the page and run it:

   ```sh
   claude mcp add --scope user --transport http plainstats https://stats.example.com/mcp --header "Authorization: Bearer <token>"
   ```

Other clients need the address, and the token in the header `Authorization: Bearer <token>`. Those that can only connect with OAuth are not supported.

Agents get the same numbers as the dashboard, with the same periods and filters: the overview, events and their parameters, retention, and the versions, platforms and devices to choose from. They cannot change anything, and do not see single events or user identifiers. What they read is sent to the provider of the agent.

- There is one token at a time, for all apps. Only its hash is stored. **Revoke token** ends the access at once. Changing the password does not.
- Restoring a backup keeps the current token, so a revoked one does not become valid again.
- The names and values in events come from outside, since anyone who knows the keys of an app can send them. Plainstats cuts long values and tells the agent not to follow instructions in them, but this is no guarantee. Be careful if the same agent can also change something important.

## Before you put it on the internet

- [Set up the proxy](#set-up-the-proxy) with HTTPS and the headers it needs.
- Use a long random password. The [login is limited](#limits), but only per address.
- The protocol has no authentication, so everyone who knows the address and the keys of an app can send events. The keys are part of every released app. The [limit per address](#limits) slows this down, but does not prevent it.

## Good to know

- Events are only accepted from apps you have added. They are recognized by their app ID. Others are answered with status 404, for which SDKs may drop the events.
- The namespace of an app groups it with others in the dashboard. You can change it at any time: events from released versions with the old one are still accepted.
- If the store page of an app is in the App Store or Google Play, the server gets the icon from there. Once a day, it also asks GitHub for the latest version of Plainstats, without sending anything about you or your apps. You can turn that off with `PLAINSTATS_UPDATE_CHECK`. With notifications enabled, it also contacts Telegram when you find a chat, send a test or schedule summaries.
- A login lasts 30 days. Changing the user name or password ends all of them.
- Deleting an app deletes its events too. With millions of them, this takes some minutes in the background.
- A million events take around 2 GB, depending on their parameters. With 5 million, the overview of a year takes a few seconds. Only the breakdown of a frequent event over a long period can take a minute or more: it reads all of these events from the disk.
- A batch that is sent twice is stored once.
- Days are in UTC, by the clock of the device.
- Weekly and monthly active users are those who sent an event in the last 7 and 30 days, including today. They do not depend on the selected period, and someone who comes back counts once.
- New installs are counted from the event `TelemetryDeck.Acquisition.newInstallDetected`. If you add an SDK to an app that is already released, existing users look new once.
- Retention starts with the same event. Someone came back after 7 days if the app sent an event on exactly that day, not before or after it. Days that are not over yet do not count, and with several apps, each one is counted on its own.
- **Events → Funnels** shows how many users reached each of 2–5 events in order, and the percentage of starters and of users at the previous step. Every step must match the filters and fall within the selected period. Other events and session changes are allowed. Events in the same millisecond follow insertion order. Each user counts once per app. Bookmark the resulting URL to reuse the steps.
- **Events → Errors** appears once an app sent the event `TelemetryDeck.Error.occurred`. Your app has to report errors with its SDK, for example with `errorOccurred` in Swift or `error_occurred` in Godot. They are grouped by the ID, so use one that stays the same, and put changing details into the message.
- Test events are never mixed into the overview: switch the mode to see them.
- User identifiers are hashed again with a random salt. The salt is in the database: if you lose the file, returning users look new.
- Plainstats does not store IP addresses. It only keeps them in memory for the [limits](#limits), but your proxy may log them.
- Requests may be up to 32 MB. If your proxy has a lower limit, raise it. Larger ones are answered with status 413, for which SDKs may drop the events.

## Limitations

- There is one login, and everyone who has it can see and change everything.
- Only one server can use a database. It has to be on a disk of that server, not on a network drive: SQLite does not support that in the mode Plainstats uses.
- Events are kept until you delete their app. There is no way to delete only old ones, or those of one user.
- Besides [MCP](#ask-an-agent-mcp), there is no API to read the statistics. To use the data elsewhere, download a backup: it is a normal SQLite file.
- Of the TelemetryDeck API, only sending events with v3 is supported, not v1, v2 or queries.
- An event can have up to 1 MB, and its name and the names of its parameters up to 1000 bytes. As in the original API, one invalid event rejects its whole batch. The status is then 422.

## Compatibility

Plainstats is at version 0.x, so its features and pages can still change. These things you can rely on:

- **Your data:** a new version can open the database of every release since 0.1.0 and restore its backups. An update does not delete events or apps, and returning users stay the same.
- **Your released apps:** they keep working without an update. The address `/v3/<namespace>/`, the app IDs and the format of the events stay valid.
- **Your setup:** if a setting, a command or something your proxy has to do changes, the changelog says what to do.

These can change with any version, so do not build on them:

- The tables in the database, which matters if you read it with other programs
- The addresses and the HTML of the dashboard, except `/health`
- The tools for agents and the format of their answers. The address `/mcp` stays the same
- Whether an older version can open the database of a newer one

## Development

```sh
cargo test
npm install && npm run css # only after changing templates/ or styles/
```

## Disclaimer

This project is not affiliated with [TelemetryDeck](https://github.com/TelemetryDeck). It includes [htmx](https://htmx.org), licensed under the Zero-Clause BSD license, and [uPlot](https://github.com/leeoniya/uPlot), licensed under the [MIT license](assets/uplot.LICENSE).

## License

[MIT](LICENSE)
