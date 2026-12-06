# ManorCloud

Lightweight self-hosted cloud storage for Raspberry Pi and other low-power devices.

[![CI](https://github.com/ADunDing/manorcloud/actions/workflows/ci.yml/badge.svg)](https://github.com/ADunDing/manorcloud/actions/workflows/ci.yml)
[![License: AGPL-3.0-or-later](https://img.shields.io/badge/license-AGPL--3.0--or--later-blue.svg)](LICENSE)

A private file storage for a household: everyone gets their own space, reachable from any
browser. A single program with no dependencies that runs comfortably on a Raspberry Pi.

> **Status: early development.** Keep a separate backup of anything important.

## Features

|                                     |                                                                                                                                                                      |
|-------------------------------------|----------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| **A cloud drive for the household** | Everyone gets their own space. Share links with a password, an expiry date or a single download. Previews, a trash bin, and uploads that pick up where they left off |
| **Flexible storage**                | Add more disks or NAS shares, share one with chosen people (view only or edit), and move someone's files to another disk in the background                           |
| **Built-in security**               | Two-factor authentication, single sign-on (OpenID Connect), a separate WebDAV password for each device, and a lockout after repeated failed sign-ins                 |
| **Easy to run**                     | One program with an SQLite database, Docker images for amd64 and arm64, and settings changed in the web page instead of in files                                     |

Every change goes through static analysis, fuzzing and vulnerability scans; see [SECURITY.md](SECURITY.md).

## Requirements

64-bit Linux (x86_64 or ARM64) with systemd and glibc 2.34 or later: Ubuntu 22.04, Debian 12,
Raspberry Pi OS (64-bit) bookworm or newer. Or anything that runs Docker.

## Install

```sh
curl -fsSL https://github.com/ADunDing/manorcloud/releases/latest/download/install.sh | sh
```

The installer prints the address to open and the first administrator's password (`admin`,
changed at first login). Missed it? `sudo systemctl restart manorcloud`, then
`journalctl -u manorcloud -n 20`.

<details>
<summary>A specific version, offline install, verifying a download</summary>

```sh
# A specific version
curl -fsSL https://github.com/ADunDing/manorcloud/releases/latest/download/install.sh | MANORCLOUD_VERSION=v0.1.0 sh

# Offline: download manorcloud-linux-<arch>.tar.gz from the releases page, then
tar -xzf manorcloud-linux-aarch64.tar.gz
cd manorcloud-*-aarch64
MANORCLOUD_SKIP_DOWNLOAD=true ./install.sh

# Every release file is signed by GitHub (needs the GitHub CLI)
gh attestation verify manorcloud-linux-aarch64.tar.gz --repo ADunDing/manorcloud
```

</details>

### Docker

```sh
docker run -d --name manorcloud --restart unless-stopped --stop-timeout 35 \
  -p 3000:3000 \
  -v manorcloud_data:/var/lib/manorcloud/data \
  -v manorcloud_db:/var/lib/manorcloud/database \
  ghcr.io/adunding/manorcloud
docker logs manorcloud
```

Or with Docker Compose, in `compose.yaml`:

```yaml
services:
  manorcloud:
    container_name: manorcloud
    image: ghcr.io/adunding/manorcloud
    restart: unless-stopped
    stop_grace_period: 35s
    ports:
      - "3000:3000"
    volumes:
      # Your files
      - manorcloud_data:/var/lib/manorcloud/data
      # The database
      - manorcloud_db:/var/lib/manorcloud/database

volumes:
  manorcloud_db:
    name: manorcloud_db
  manorcloud_data:
    name: manorcloud_data
```

```sh
docker compose up -d
docker compose logs manorcloud
```

The log shows the first administrator's password. Settings below go in as `-e NAME=value`
(Compose: `environment:`). To upgrade, `docker compose pull && docker compose up -d`, or pull and
recreate the container; your files and the database stay in their volumes.

Your files and the database are in separate volumes, so either can live on a disk instead: use a
folder on it in place of the volume name (for example `- /mnt/disk1/manorcloud:/var/lib/manorcloud/data`)
and give the folder to the container's user first:

```sh
sudo mkdir -p /mnt/disk1/manorcloud
sudo chown 65532:65532 /mnt/disk1/manorcloud
```

More disks are mounted and given to the container's user the same way (`/mnt/disk2:/mnt/disk2`).

## Configuration

Almost everything is set in **Administration** in the browser. Only these are in
`/etc/manorcloud/manorcloud.env` (then `sudo systemctl restart manorcloud`):

| Setting                   | Default                                               | Meaning                                  |
|---------------------------|-------------------------------------------------------|------------------------------------------|
| `MANORCLOUD_BIND`         | `127.0.0.1:3000`                                      | Use `0.0.0.0:3000` for other devices     |
| `MANORCLOUD_DATA_DIR`     | `/var/lib/manorcloud/data`                            | Where files are stored                   |
| `MANORCLOUD_DATABASE_URL` | `sqlite:///var/lib/manorcloud/database/manorcloud.db` | Must be on a local disk                  |
| `MANORCLOUD_TLS_CERT`     | (none)                                                | PEM certificate, to serve HTTPS directly |
| `MANORCLOUD_TLS_KEY`      | (none)                                                | Its private key                          |

### More disks

Mount the disk under `/mnt`, `/media` or `/srv`, give it to ManorCloud, then add `/mnt/disk2` in
**Administration → Storage**:

```sh
sudo chown manorcloud: /mnt/disk2
```

Each person's files can then be moved there in **Administration → Users**. If a disk isn't
mounted, ManorCloud refuses to write there instead of filling the empty folder.

### HTTPS

ManorCloud is meant for your home network. Before exposing it to the internet, put a reverse
proxy such as Caddy or nginx in front of it and enter the proxy's address in
**Administration → Reverse proxy**, or set the two TLS settings above.

### WebDAV

Turn it on in **Administration → Storage**, create an app password in **Settings → WebDAV**, and
connect to `https://your-server/dav/` with your username and that password.

- **macOS**: Finder → Go → Connect to Server (⌘K)
- **Windows**: Map network drive. Needs HTTPS, and files are limited to 50 MB unless you raise
  `FileSizeLimitInBytes` in the registry
- **rclone**: storage type `webdav`, vendor `owncloud` (keeps modification times)

## Everyday tasks

| Task                  | Command                                                       |
|-----------------------|---------------------------------------------------------------|
| Upgrade               | Run the install command again; nothing is lost                |
| Status / logs         | `systemctl status manorcloud` / `journalctl -u manorcloud -f` |
| Uninstall, keep files | `sudo manorcloud uninstall`                                   |
| Uninstall, delete all | `sudo manorcloud uninstall --purge`                           |

## License

[AGPL-3.0-or-later](LICENSE): use, modify and share freely. If you run a modified version as a
service for others, make your source code available to them.
