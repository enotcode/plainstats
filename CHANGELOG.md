# Changelog

What is new for those who use Plainstats, the newest version first. The format follows [Keep a Changelog](https://keepachangelog.com).

## [Unreleased]

## [0.5.0]

### Added

- **Events → Funnels** shows how many users reached each step in a sequence of events and how many converted from the first and previous steps.
- **Events → Errors:** the errors that apps report with the event `TelemetryDeck.Error.occurred`, by their ID: how often each occurred, for how many users and in which app versions, with the latest message.

### Fixed

- Cleanup keeps the newest backup when it reuses a filename and finishes in a later second.
- The backup list orders local copies by when they were completed, including copies whose filenames were reused.
- A command-line backup leaves an existing `.unfinished` file alone. It refuses to replace a target that has SQLite journal files beside it, which could otherwise change the contents of the new copy.
- Interrupted backup copies are cleaned up at startup and after another backup in the same directory. Active copies are kept.
- A batch arriving during a command-line restore is checked against the restored apps before it is saved, so the server cannot confirm events for an app that no longer exists.
- A backup can be made from a database inside an interrupted backup directory without cleanup deleting the source.
- Links to a deleted app no longer show its events while they are being deleted in the background.
- **Funnels** trims spaces around event names, reports invalid steps, and shows very small conversions and drop-offs without rounding them to 0% or 100%.

### Changed

- The command-line backup requires a new filename and leaves existing files untouched, including when another process creates the target at the same time.
- Databases in the same directory now have separate backup directories. Each directory is named after its database with `.backups` appended. Older copies remain in `backups` and can be imported.
- An explicitly invalid `isTestMode` value rejects the whole event batch with HTTP 422, rather than counting it as production. Boolean values and the strings `true` and `false` are accepted.

## [0.4.1]

### Fixed

- If a backup fails after several were made in the same second, cleanup keeps the newest existing copy.
- Restores through different symbolic links to the same database cannot run at the same time and lose events.
- Startup cleanup no longer removes temporary files used by active backup operations.
- After a command-line restore, the server resumes deleting events of apps whose deletion was unfinished in the restored backup.
- Restoring a backup from the command line waits for an active Telegram operation, so it cannot overwrite the restored notification settings.

### Changed

- Settings sections are ordered alphabetically.
- The accent color is shared across browsers and used in Telegram summaries. The light or dark theme remains local to each browser.

## [0.4.0]

### Added

- **Settings → MCP:** agents such as Claude Code can read the statistics and answer questions about them. Create a token there and connect the agent to `/mcp`. The access is read-only, off until there is a token, and can be revoked at any time.
- **Settings → Appearance:** choose the accent color of charts, links and selected items. Green stays the default, and the choice is saved in the browser.

### Changed

- **Backups** and **Notifications** are now sections of the new **Settings** page, so the navigation is shorter. Their addresses stay the same.

### Fixed

- **Live** refreshes after a backup is restored, so it shows events from the restored database.
- Backups made in the same second no longer replace one another.
- Concurrent restores are rejected while another restore is in progress, preventing events from being lost.
- **Retention** can be filtered by version, platform and device even if some installs were sent without them. Before, the page only showed an error.
- **Retention** does not count users as new if they install an app again after a longer time. Before, the numbers of the same week could change with the selected period.
- Restoring a backup from the command line while the server runs does not lose events that arrive at the same moment.
- **Live** says so when more events arrive at once than it can show, instead of leaving them out silently. It keeps the last 500 on the page, so it does not get slower when it stays open for long.
- **Notifications:** a bot token and a chat that are entered but not saved yet are only kept for the login that entered them. Before, every login saw the chat and could use the token.

## [0.3.1]

### Changed

- Breakdowns of frequent events over long periods use less temporary space and run faster, especially when events have many parameters.
- The menu for platforms, versions and devices is now called Filters and shows what is chosen next to it. On phones it is as wide as the page.
- The page of an app without events has a button that opens Live, to check that the first event arrives.
- **Notifications** first connects Telegram and then only shows the schedule. The bot and the chat can be changed with the gear button, and the current ones are used until the new ones are saved.
- The bundled Caddy setup enables IPv6 on the Compose network. If you already use it, recreate the network as described in the README.

### Fixed

- Reloading **Notifications** after sending a form does not ask to send it again.

## [0.3.0]

### Added

- Optional daily and weekly Telegram summaries with a chart and per-app changes. Set `PLAINSTATS_NOTIFICATIONS=true` to show **Notifications**.
- A dot on the **About** button shows that there is a new version, and **About** links to its release page. For this, the server asks GitHub once a day. `PLAINSTATS_UPDATE_CHECK=false` turns that off.
- **Filter by version, platform and device:** a new menu next to the period limits the overview, events and retention to a part of the users, for example those with the newest version on iOS. Under **Retention**, it counts what they had when they installed the app.
- The overview shows weekly and monthly active users: how many used your apps in the last 7 and 30 days, whatever period is selected.
- **Retention:** a new page shows how many new users came back the next day, after 7 days and after 30 days, in total and for each week of installs.
- **Backups** shows how much space the database takes, and how much of it is empty, for example after an app was deleted.

### Changed

- Navigation links that do not fit on smaller screens move into a **More** menu.

## [0.2.2]

### Added

- The page of an app shows when its last event arrived, and what to check if events do not arrive.
- The server log says when an update of the database starts and when it is done.
- The README explains how to update and how to go back to an older version, what Plainstats cannot do, and what stays compatible.

### Changed

- **My apps** shows when the last event of an app arrived at the server, not the time of the device, which may be wrong.
- The overview, its top 5 lists and the events are several times faster if there are many events. The first start after the update takes longer with a large database, around 30 seconds for 5 million events, and the database gets around 10% larger.
- Breakdowns that take long do not keep other pages waiting anymore.
- The server starts faster with a large database.

### Fixed

- Docker could report the server as unhealthy while an update prepared a large database, so a hosting panel might have stopped it. It now has 30 minutes for that.
- Deleting an app with many events stopped the whole server for as long as it took, sometimes minutes: no page could be opened and no events were stored. They are now deleted in the background.

## [0.2.1]

### Added

- Backups can be restored with a button, without stopping the server. The current database is saved as a new backup first.
- Backups are checked for damage when they are made and before they are restored, or at any time with a button.
- A downloaded backup can be uploaded, for example to move to a new server.
- `plainstats check <file>` and `plainstats restore <file>`. With `-` instead of a file, they read from the input, and `plainstats backup -` writes to the output. The README shows how another computer can get backups this way.
- The overview shows the top 5 app versions, platforms, devices and events, each with its share of users.
- Limits per address: 600 batches of events per minute, which you can change with `PLAINSTATS_RATE_LIMIT`, and 10 wrong passwords at the login, then one per minute. If you use your own proxy, check that it sends `X-Forwarded-For`: otherwise all devices share the limits.
- The README explains how to set up a proxy, with an example for nginx.
- About: a button in the header shows what Plainstats is, its version and a link to GitHub.

## [0.2.0]

### Added

- Backups: Plainstats makes one every day and keeps the last 7. On the new page, you can change or turn off the schedule, make one at once, download and delete them.
- A health check: Docker and hosting panels can see whether the server works. It is available at `/health` too, for example for a monitoring service.

### Changed

- The app, the kind of events and the period stay as you chose them, also after you visit another page or close the browser. Live has its own choice of test or production events, and shows all of them at first.
- On phones, Live shows the parameters of an event below each other, together with its app, user and session.
- The page of an app leads to its statistics, and addresses that do not exist to a page that does.
- Under Events, the whole line of an event can be clicked, not only its name.
- Live is much faster with a filter if there are many events. The first start after the update takes a few seconds longer with a large database.

### Fixed

- A single small request could take about 1 GB of memory, even without the keys of an app.
- Events of the Kotlin SDK could be lost after a long time without a connection: requests may now be up to 32 MB instead of 10 MB. If your proxy has a lower limit, raise it.
- Events with very long or very many parameters made Live and the breakdown unusable. Long values are now cut on the page, but stored completely.
- The command that restores a backup deleted the latest events if it did not find the file. See the README.
- The server could not be stopped as long as a request was unfinished. It now waits for 5 seconds at most.
- Live with the name of an event did not show new events of devices that had been offline. After an app was deleted, an open page could miss some.

## [0.1.2]

### Added

- App icons from the App Store and Google Play, if the app has a link to its store page. The server gets them from there and keeps them.
- Numbers in a breakdown, such as levels, can be listed in their order instead of by frequency.
- Errors in the details of an app are shown next to their fields while you type. There are hints if the name is already in use or if there will be no icon.
- `https://` is added to links to store pages.

### Changed

- The dashboard says "users" instead of "players", because it is not only for games.

## [0.1.1]

### Added

- Events: how often each event was sent and by how many users, compared with the previous period.
- A page for each event with charts per day, and a breakdown by any parameter.
- Live can show only the events with one name.
- `plainstats backup <file>` saves a copy of the database while the server is running.

### Fixed

- Plainstats does not start in Docker without a volume at `/data`, instead of losing data with the next deployment.
- Slow pages no longer keep new events waiting.
- Styles and scripts are up to date after an update, also behind a caching proxy such as Cloudflare.
- Proxies are told not to add their own scripts to the dashboard.

## [0.1.0]

The first version.

### Added

- Accepts events in the format of the TelemetryDeck ingest API v3.
- Overview: users, sessions and new installs per day.
- Live: events as they arrive.
- Apps with generated keys for the SDK.
- A login, and light and dark themes.
- A Docker image and a Compose setup.

[Unreleased]: https://github.com/enotcode/plainstats/compare/v0.4.1...HEAD
[0.4.1]: https://github.com/enotcode/plainstats/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/enotcode/plainstats/compare/v0.3.1...v0.4.0
[0.3.1]: https://github.com/enotcode/plainstats/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/enotcode/plainstats/compare/v0.2.2...v0.3.0
[0.2.2]: https://github.com/enotcode/plainstats/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/enotcode/plainstats/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/enotcode/plainstats/compare/v0.1.2...v0.2.0
[0.1.2]: https://github.com/enotcode/plainstats/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/enotcode/plainstats/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/enotcode/plainstats/releases/tag/v0.1.0
