# Sharing

How [sharing](../setup/sharing.md) works inside, and which rules a change has to keep.

## Terms

| Term | Meaning |
|---|---|
| Owner | The principal (user or group) the collection belongs to |
| Sharee | The principal it is shared with. For a group, the group itself, not its members |
| Home | The principal in the path, `/caldav/principal/<home>/<name>` |
| Share | A row that is both the permission and the sharee's view (name, colour, order) |
| Copy | A path that leads to a share (`ResolvedKind::Copy`). Nothing is copied: there is one object |
| Author | The sharee that created an object. Without one, the owner did |
| Level | How much of an object somebody sees, 0 (hidden) to 4 (full) |
| Policy | The levels the owner chose for private and confidential objects of a calendar |

## Path of a request

```
/caldav/principal/bob/family_shared_by_alice/event.ics
        │
        ▼  access::check_home         may the user use bob's home?          no: 403
        ▼  access::resolve_calendar   what is (bob, family_shared_by_alice)? nothing: 404
           Resolved { owner: alice, id: family, home: bob, kind: Copy { access, policy } }
        ▼  Resolved::check(Need)      does the share allow this?             no: 403
        ▼  shared::*                  reads give views, writes go to ShareStore
```

| Where | What |
|---|---|
| `crates/store/src/access.rs` | Who may do what. The only module that creates a `Resolved` |
| `crates/store/src/shared.rs` | The one place that decides how objects are read and written through a `Resolved` |
| `crates/store/src/share.rs` | The `ShareStore` trait, access levels, reasons to refuse |
| `crates/ical/src/visibility.rs` | Levels, views, alarms. Works on iCalendar text only, without a store |
| `crates/store_sqlite/src/share_store.rs` | The tables, and the writes of sharees |
| `crates/store_sqlite/src/calendar_store/mod.rs` | The writes of owners (`check_owner_write`, `hidden_from_owner`) |
| `crates/frontend/src/routes/sharing.rs` | The web pages |
| `src/commands/share.rs` | The command line |

Routes never call a store for objects themselves. A new route that reads or writes objects
resolves the path, checks the `Need` and uses `shared`. Add it to the route matrix in
`tests/integration_tests/sharing.rs` too.

## Tables

| Table | One row per | Holds | Ends with |
|---|---|---|---|
| `calendar_shares`, `addressbook_shares` | Collection and sharee | Access, name in the sharee's home, own display name, colour, order | Collection, sharee |
| `calendar_visibility` | Calendar | Policy. No row means hidden for both | Calendar |
| `principal_emails` | Principal | Address in lowercase, unique | Principal |
| `calendar_object_sharees` | Object and sharee | The sharee's alarms | Share, object |
| `calendar_object_authors` | Object a sharee created | The author | Object. **Not** the share |

- The object row stays as it was before sharing existed. The alarms in it are the owner's.
- Rows about calendar objects also hold the `uid` and only count while it matches: a file name can
  be used again for another object.
- `calendar_object_authors.author` is `ON DELETE RESTRICT`. If a principal could go without its
  private objects, they would become visible to the owner. `remove_principal` deletes those
  objects first.

Released migrations are never edited. Add a new one.

## Who sees what

`CLASS` decides. No class and `PUBLIC` are public, an unknown class counts as `PRIVATE`
(RFC 5545, 3.8.1.3), and the strictest class of all components decides for the whole object.

| Object created by | Not public: the owner sees | the author sees | other sharees see |
|---|---|---|---|
| The owner | Full | – | The policy's level |
| A sharee | **Hidden** | Full | **Hidden** |

Public objects are full for everyone. `personal_level` and `owner_level` are this table in code.

Below level 4, a view keeps only the properties on an allowlist (`ALLOWED`), parameters included.
What the list does not name cannot leak, so a new property needs a decision, not a fix. Journals
are text and have no partial view: below 4 they are hidden. An object that cannot be parsed is
hidden, never passed on as it is.

A view has its own `ETag`, made from the view. Two people can have different `ETag`s for one object.

## Writes through a share

`put_copy_object` and `delete_copy_object` do everything in one `BEGIN IMMEDIATE` transaction, the
check that the share still exists included. The route has checked it too, but that was before the
transaction.

| Refused | Answer |
|---|---|
| Share ended, or object hidden (delete) | `404` |
| Read-only share | `403` |
| Object not fully visible (`CopyRule::Level`) | `403` |
| Other `CLASS` than before, not by the author (`CopyRule::Class`) | `403` |
| File name of a deleted object that the sharee cannot add again (`CopyRule::TrashHref`) | `409` |
| UID used by another object, also a hidden one or a deleted one that the sharee cannot add again (`CopyRule::ForeignUid`) | `409`, for calendars with the `no-uid-conflict` precondition |
| Other UID under the same file name (`CopyRule::UidChanged`) | `409` |
| `If-Match` or `If-None-Match`, compared with the sharee's view | `412` |

If the stored object is not exactly what the client sent, the answer has no `ETag` and the client
reads it again.

Owners write as before, with one more check in the same transaction: an object with an author must
be public and keep its class. Otherwise `403`, and `404` for deleting or restoring a hidden one.

### Alarms

`with_stored_alarms` puts the owner's alarms back into what a sharee sends and `alarms_of` stores
the sharee's separately, by `RECURRENCE-ID`. `personal_view` puts them together again for reading.
Thunderbird's `X-MOZ-LASTACK` and `X-MOZ-SNOOZE-TIME*` belong to the alarms. The text of alarms copied
to further occurrences is limited (`MAX_COPIED_ALARMS`), or a small request could grow without
bound.

### Adding deleted objects again

Clients write an object again to undo its deletion, or because they did not know about it, some
under a new file name. The object in the trash bin is live again then, under the new name, with its
author and everyone's alarms. Who deleted it does not matter. The sharee must have seen it:

- its level is full for the sharee, with today's policy,
- and the share is not younger than the deletion (`created_at`), unless the sharee is the author.

The second condition also keeps a secret. Without it, somebody who is new could tell a hidden object
from a deleted one: only the hidden one would be refused. So both get the same answer, and a new
reason to refuse must not get another one.

Owners can do the same with everything that is not hidden from them (`claim_trashed_object`, for
calendars and address books). Contacts have no unique UID in the database: owners can have several
with the same one, sharees cannot add another, only undo the deletion of one that was there. An
empty UID counts as none. The column `uid` is there to find them; contacts from before it get it at
the first start (`fill_uids`).

## Sync

Everybody who uses a calendar shares its change log and sync token. The log only says *that* an
object changed, and `shared::sync_changes` decides for each viewer whether it is reported as
changed or removed.

Two rules follow. Breaking them loses changes without an error:

1. **Whatever changes a view is logged**, even if the object did not change: a new policy, or the
   end of a share whose sharee had alarms. This also holds while the calendar is not shared,
   because a client may come back with an old token after it is shared again.
2. **The token is never newer than what was read.** The log is read first, then the policy and the
   personal data. What is written in between comes with the next sync.

Objects hidden from a client are reported as removed, so it learns their file names. To avoid
that, the server would have to record what each client has seen.

### Order of reading

Objects are loaded first, then `Views` with the authors. In the other order, a private object
created in between would have no known author and be shown to the owner.

## Push

A write notifies the topic of the owner's calendar, which all sharees subscribe to. Messages have
no content. Subscriptions through a share expire after 7 days at most, because the push service
cannot be told that a share ended.

## Log

Nothing of an object, no credentials and no headers go into the log, also not for refused requests.
New `#[instrument]` attributes need `skip` for bodies, headers and objects
(`test_the_log_has_no_content_and_no_credentials`).

## Web pages

Forms are plain HTML. Every `POST` must come from the same host, as the session cookie alone would
let another site of the same domain post for the user. `Sec-Fetch-Site` decides, and only without
it `Origin`, then `Referer`: behind a proxy that sets `Referrer-Policy: no-referrer`, browsers send
`Origin: null` and no `Referer`. The confirmation page repeats only what the user typed. The error after confirming does tell whether an address has
an account.

## Tests

| File | Covers |
|---|---|
| `crates/ical/src/visibility.rs` | Levels, views, alarms per occurrence |
| `crates/store_sqlite/src/share_store/tests.rs` | Shares, names, addresses, trash bin, migrations with existing rows |
| `crates/store_sqlite/src/share_store/copy_tests.rs` | Reads and writes of sharees, private objects, undo, sync, races |
| `tests/integration_tests/sharing.rs` | HTTP: every route for every role, web pages, log |
| `tests/integration_tests/visibility.rs` | What is left of an object at each level (snapshots) |
| `tests/integration_tests/access.rs` | Own, foreign and group collections without shares |

`test_canary_never_leaks` puts a marker into every property of a hidden object and looks for it in
every answer. Extend it when an answer can contain something new.

After changing a query, update the files in `.sqlx` with
[`cargo sqlx prepare --workspace -- --all-targets --all-features`](https://docs.rs/sqlx/latest/sqlx/macro.query.html#offline-mode).
The container image is built without a database and needs them.
