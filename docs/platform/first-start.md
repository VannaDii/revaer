# First Start

> How Revaer gets its database, with the compose file or with a PostgreSQL server you already run.

Revaer needs PostgreSQL 18 or newer. On its first start it takes an admin login once, creates its own logins and database, and loads the schema. From then on it uses only a restricted login that it made itself, and no longer needs the admin login.

> **Not ready for installing yet.** The published image does not contain the web pages, does not start without a separate licence file, and allows setup only from inside the container. Until those three are solved, the steps below prepare the database but do not reach a setup page in the browser.

## With the compose file

`compose.yaml` in the repository root runs Revaer with its own PostgreSQL 18.6, the version Revaer is tested on. PostgreSQL is not reachable from outside the compose network.

1. Make a password for PostgreSQL's admin login, next to `compose.yaml`:

    ```sh
    mkdir -m 700 secrets
    openssl rand -hex 24 > secrets/database-admin-password
    chmod 644 secrets/database-admin-password
    ```

    The file must be readable for Revaer's user inside the container. The folder keeps other users of the machine out.

2. Name the image to run and start:

    ```sh
    export REVAER_IMAGE=<image>
    docker compose up -d
    docker compose logs revaer
    ```

3. After the first start, Revaer no longer needs the password. Keep a copy in your password manager, because PostgreSQL still accepts it, then empty the file:

    ```sh
    : > secrets/database-admin-password
    docker compose up -d --force-recreate
    ```

    The file itself must stay, because compose refuses to start without it.

## With your own PostgreSQL server

Set these for Revaer and start it:

| Setting | Value |
| --- | --- |
| `REVAER_DATABASE_ADMIN_URL` | The server and admin login, without a password: `postgres://admin@db.example:5432/postgres` |
| `REVAER_DATABASE_ADMIN_PASSWORD_FILE` | A file that contains only the password |

The admin login may be a superuser, but it only needs the rights to create databases and logins (`CREATEDB CREATEROLE`). Both settings can be removed after the first start.

If you prefer to prepare the database yourself, set `DATABASE_URL` to a sealed Revaer database. Revaer then skips everything on this page.

## What the first start does

1. It checks that the server is PostgreSQL 18 or newer, before it creates anything.
2. It checks that the server has no `revaer` database and no `revaer_owner` or `revaer_runtime` login. If one exists, Revaer stops, names it and changes nothing.
3. It saves the restricted login in `/config/database.json`, which only Revaer's user can read.
4. It creates both logins and the database, and loads and seals the schema.
5. It disables `revaer_owner` and removes its password.
6. It signs in as `revaer_runtime` and checks the result.

If the first start is interrupted, start Revaer again with the same admin settings and it continues. It never deletes anything on the server.

**Keep `/config/database.json`.** It is the only copy of the restricted login's password. Back up the `config` volume together with the database.

## The address Revaer listens on

`REVAER_BIND_ADDR` sets the IP address Revaer listens on once setup is finished, and wins over the saved address. `0.0.0.0` means every network address, which a container needs. During setup Revaer listens only on its own machine, and this setting has no effect yet. A value that is not an IP address stops the start.

**After a factory reset, restart Revaer.** Until then it still listens on the network, so it refuses to start or finish setup. After the restart it listens only on its own machine again and setup is open there.

## When it does not start

The first line in the log starts with "Revaer could not start:" and says what to put right. It never contains a password or an address.

| Message | What to do |
| --- | --- |
| the first start needs the admin password | Check that `REVAER_DATABASE_ADMIN_PASSWORD_FILE` names a file that is not empty |
| the database server refused the admin login | The password or login is wrong. With compose, PostgreSQL keeps the password from the first time its volume was created |
| the server already has the database revaer | Another Revaer uses this server, or `/config` was lost. Restore `/config`, or use another server |
| the first start did not finish | Set both admin settings again |
| could not read … Permission denied | Make the password file readable for Revaer's user |
