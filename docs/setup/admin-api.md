# Admin API

An internal HTTP interface for a service that runs next to RustiCal and decides who may use it.
With it, the service manages

- accounts: create, disable, enable, delete
- app tokens: list, create, revoke
- calendars, task lists and address books: list, create, rename
- shares: list, create, change, end

without the command line and without access to the database. No request returns or accepts events,
tasks or contacts.

It is off by default. For people there is the web frontend and the [command line](sharing.md#command-line).

!!! danger "Whoever can use it can read everything"
    It creates app tokens for any account. Treat its secret like the database itself.

## Switch it on

Create a secret, readable only for RustiCal and the service that uses it:

```sh
(umask 077 && openssl rand -base64 32 > /etc/rustical/admin-secret)
```

```toml
[admin_api]
bind = "unix:/run/rustical-admin/socket"
secret_file = "/etc/rustical/admin-secret"
```

Or as environment variables: `RUSTICAL_ADMIN_API__BIND`, `RUSTICAL_ADMIN_API__SECRET_FILE`.

RustiCal refuses to start if the file is missing or the secret is empty, shorter than 32 characters
or obviously weak. A new secret works after a restart.

### Socket or port

`bind` takes the same values as `http.bind`, but it is always a listener of its own. The public port
knows nothing of these paths, so a reverse proxy in front of it cannot pass them on.

**A Unix socket is the better choice**, also between two containers on one host. A TCP port can be
reached by everything in the same container network, and usually that includes the reverse proxy: one
wrong line in its configuration, and the port is public. A socket can only be reached by a container
that has its directory mounted.

RustiCal makes the socket accessible for its own user and group. If the service runs as another
user, give it the group:

```yaml
services:
  rustical:
    environment:
      RUSTICAL_ADMIN_API__BIND: unix:/run/rustical-admin/socket
      RUSTICAL_ADMIN_API__SECRET_FILE: /run/secrets/rustical-admin
    volumes:
      - admin-socket:/run/rustical-admin
    secrets: [rustical-admin]
  service:
    group_add: ["0"] # the group RustiCal runs as, 0 in the official image
    volumes:
      - admin-socket:/run/rustical-admin
    secrets: [rustical-admin]

volumes:
  admin-socket:
secrets:
  rustical-admin:
    file: ./rustical-admin-secret
```

Mount the directory, not the socket: RustiCal creates a new socket at every start. Mount it nowhere
else.

If it has to be a port, use one that is not published, in a network that only the two share.

## Use it

```sh
sed 's/^/Authorization: Bearer /' /etc/rustical/admin-secret |
  curl --unix-socket /run/rustical-admin/socket -H @- http://localhost/v1/accounts/alice
```

The pipe keeps the secret out of the list of processes.

[`openapi.json`](https://github.com/jean-lucmakiola/rustical/blob/hortula/crates/admin_api/openapi.json)
describes all requests and answers, in OpenAPI 3.0. Clients can be generated from it, for Go with
[oapi-codegen](https://github.com/oapi-codegen/oapi-codegen):

```sh
go run github.com/oapi-codegen/oapi-codegen/v2/cmd/oapi-codegen@latest \
  -generate types,client -package rustical -o client.gen.go openapi.json
```

Every error has the same shape. `code` is stable, `message` is for people:

```json
{ "code": "account_not_found", "message": "There is no such account" }
```

### Repeating requests

If the service does not know whether a request arrived, it can send it again:

| Request | The second time |
|---|---|
| Create an account or a collection (`PUT`) | `200` instead of `201`, and nothing changes, not even the name. `409` if what exists is something else: an account that is disabled instead of enabled, a calendar with other components |
| Share (`PUT`), enable, disable, rename (`PATCH`) | The same again |
| Delete, revoke, end a share (`DELETE`) | `404`: it is gone already |
| Create an app token (`POST`) | **Another app token.** List them and revoke the one whose secret got lost |

Once RustiCal has read a request, it completes the change even if the service closes the connection
before the answer.

### Accounts

The id of an account is what the user signs in with. With [OpenID Connect](oidc.md) that is the value
of `claim_userid`: an account created here with the same id is the one the user gets.

Give every account a `displayname`, above all if the ids are numbers of an identity provider. Without
one, others see the id wherever a name belongs. If the name changes, send it with `PATCH`: that
changes nothing else, so it can happen at any time and for disabled accounts too. Signing in with
OpenID Connect neither sets nor changes it. [Where others see it](sharing.md#names).

What it means that an account is disabled is described [here](sharing.md#disabling-a-user).

Deleting an account that owns collections, also in the trash bin, is refused with
`account_owns_collections`, unless the request says `?delete_collections=true`. Then the collections
are gone for everyone they are shared with. Either everything is deleted or nothing.

!!! note
    With `allow_sign_up`, somebody the identity provider still knows gets a new, empty account when
    they sign in again. Delete the user there first.

### An account for a group of people

A family, for example, can be an account of its own that owns the common calendars and that nobody
can sign in to:

1. `PUT /v1/accounts/family-1` with `{"enabled": false}`
2. `PUT /v1/accounts/family-1/collections/calendar/shared` with
   `{"displayname": "Family", "components": ["VEVENT"]}`
3. `PUT /v1/accounts/family-1/collections/calendar/shared/shares/alice` with `{"access": "write"}`,
   the same for every other member

Unlike in a [group of RustiCal](sharing.md) each member has their own access, reminders and private
items. Take care that the id of such an account can never be the one of a user.

### Ids

Never use the id of a deleted account again for somebody else. A web session of the old account that
is still open (at most two hours after its last use) would be valid for the new one. And an app that
has synced a collection does not notice that the one with the same address is new: it keeps what
was in the old one and can miss what is in the new one. The ids of an identity provider and random
ids are safe.

## Log

Every change is logged with what was done, the account and, where there is one, the collection, the
other account and the id of the app token, at the level `info`. Refused requests without the right
secret are logged at `warn`. Requests to the admin API never put display names, names of app tokens
or secrets into the log.

```text
INFO rustical_admin_api::shares: admin API: collection shared account="family-1" kind=Calendar collection="shared" sharee="alice" access="write"
```
