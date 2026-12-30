# Sharing

A calendar or an address book can be shared with single users and with groups, read-only or with
write access. A share is a normal collection in the other person's account, so any CalDAV or
CardDAV client can use it without support for sharing.

There are two ways to use a collection together:

| | Shared collection | Collection of a group |
|---|---|---|
| Belongs to | One user | The group |
| Who manages it | The owner | Every member |
| Access | Per share: read, or read and write | Every member: everything |
| Where it appears | In the home of whom it is shared with | In the group's home, which [some clients](client.md#caldav-vs-caldav-compat-relevant-for-group-sharing) do not find |
| Private items, personal reminders | Yes | No, all members see the same |

This page is about shared collections. A group can also share its collections, and a collection can
be shared with a group.

## Share a collection

Open the calendar or address book in the web frontend and choose **Sharing**.

1. Enter the user or group: its id or, if RustiCal [knows it](#sharing-by-e-mail-address), the
   e-mail address.
2. Choose *Read only* or *Read and write*.
3. Check the summary and confirm.

On the same page you change the access of a share or end it. The other person finds the collection
in the account after the next refresh, named `<id>_shared_by_<owner>` in its path and with the
name its owner gave it.

!!! warning
    A share appears without asking the other person. They can remove it at any time.

Birthday calendars and calendar subscriptions cannot be shared, and neither can a collection you
only have through a share.

### Names

The pages about sharing show users and groups with their display name, or with their id if they have
none. Wherever it matters who somebody is, the id stands next to the name: several users can have the
same name, and at many identity providers everyone chooses their own. Apps get the owner of a shared
collection as an address (`DAV:owner`) and can read the display name there. Whether they show it
depends on the app.

A new name is not pushed to devices, and it does not count as a change of the collection. A page has it
when it is loaded again, an app when it asks for the owner again, usually with the next refresh of
its list of calendars. The path of a shared collection (`<id>_shared_by_<owner>`) has the id and stays.
Some apps show it for a collection without a name, so give shared collections one.

### With a group

Everyone who is or becomes a member has the access. The group counts as one: its members have one
name and colour for the collection, one set of reminders, and see each other's private items.

### Sharing by e-mail address

RustiCal knows a user's address

- from the [identity provider](oidc.md#e-mail-addresses), if it says that the address is verified, or
- from the command line: `rustical principals edit <user> --email <address>`.

An address belongs to one user. If the identity provider gives it to another user, it moves there.
If an input is the id of one user and the address of another, nothing is shared.

## What a share allows

| | Read only | Read and write | Owner |
|---|---|---|---|
| See items ([private ones](#private-items) aside) | Yes | Yes | Yes |
| Add, change and delete items | No | Yes | Yes |
| Own name and colour for the collection | Yes | Yes | Yes |
| [Own reminders](#reminders) | No | Yes | Yes |
| Remove the collection | Only from their own account | Only from their own account | For everyone |
| Share it, change description or time zone | No | No | Yes |

If someone deletes the shared calendar in their app, only their share ends. The calendar and its
content stay.

Your own name and colour are changed in the app, if it can do that, or in the web frontend under
**Sharing**, where you also remove shares.

## Private items

An event or task can be marked private or confidential (`CLASS:PRIVATE`, `CLASS:CONFIDENTIAL`) in
most apps. In a shared calendar this means:

**What the owner marks** appears to the others as the owner chose on the calendar's sharing page.
The default is *Hidden* for both.

| Level | Others see |
|---|---|
| 0 Hidden | Nothing |
| 1 Busy | Time, repetition, status |
| 2 Title | and the title |
| 3 Title and location | and the location |
| 4 Everything | Everything except reminders |

Confidential items never show more than private ones. Items below level 4 cannot be changed by
others.

**What others add and mark** is visible only to who added it. Nobody else sees it, the owner
included, whatever the calendar's setting is. The owner is not told that such items exist and
cannot change, delete or restore them.

Only who added an item, or the owner for the owner's items, can mark it private or make it public
again. RustiCal refuses this for everyone else (`403`).

If one occurrence of a series is private, the whole series is. A class RustiCal does not know
counts as private. Contacts have no such mark: everyone sees all of them.

!!! note "Hidden from other users, not from the server"
    Private items are stored like all others. Who runs the server can read them in the database,
    and they use space in the owner's calendar.

## Reminders

Everyone has their own reminders, for events and tasks. A reminder you set is visible only to you,
others cannot change it, and it stays when somebody moves the item. Dismissing or snoozing a
reminder in Thunderbird is personal too.

When someone adds an item with a reminder, the others see the item without one. Clients can add
default reminders on the device.

Limits:

- With read-only access, the server cannot store reminders for you.
- If a whole series moves, reminders on its single occurrences are lost.
- "This and all future events" creates a new series in most clients. Others have no reminders on it.
- The owner loses the reminder on a single occurrence if somebody else removes that occurrence and
  adds it back.

## Deleting and undoing

What someone deletes through a share goes to the owner's trash bin. Everyone who can change items
in the calendar or address book can add it again, no matter who deleted it and whether that person
still has access: with the undo of an app that has one, or because the app of somebody else uploads
its copy. All get their reminders back.

That needs access since before the item was deleted, and an item they could see completely. What
others marked private stays out of reach.

If several people add the same item again at the same time, it is there once. The apps of the others
get an error or replace the first version, as with any item that is changed twice.

The web frontend restores whole calendars and address books, but not single items. Once the undo is
gone, only the administrator can get an item back, from the database or a backup.

An item cannot be added (`409`) while there is another one with the same UID: one with another file
name, one that is hidden, or one that was deleted before the person had access. The answer does not
say which. Clients create unique UIDs, so this only happens with imports and copies. Another item
with the file name of a deleted one cannot be added either: it would replace that one.

## When a share ends

| | |
|---|---|
| Items they added | Stay, and are the owner's from then on |
| Private items they added | Stay hidden from everyone. They are there again if the calendar is shared with them again |
| Their reminders, name and colour | Deleted |
| Copies on their devices | Removed by the app at the next sync, if it does so |
| [WebDAV Push](https://github.com/bitfireAT/webdav-push/) | Messages without content may still arrive for up to 7 days |

If the owner moves the calendar to the trash bin, it disappears for everyone and comes back when it
is restored. If it is deleted for good, everything in it is deleted, private items of others
included.

## Administration

### Command line

```sh
# <owner> <collection id> <user, group or e-mail address>
rustical share calendar add alice family bob --access write
rustical share calendar list alice family
rustical share calendar remove alice family bob

rustical share addressbook add alice contacts group.team   # read-only is the default

# What others see of the owner's private and confidential items (levels as above)
rustical share visibility alice family
rustical share visibility alice family --private 1 --confidential 0

rustical principals edit bob --email bob@example.com
rustical principals edit bob --remove-email
```

`add` for an existing share changes its access. `remove` takes the id, not the address.

### Disabling a user

```sh
rustical principals disable bob
rustical principals enable bob
```

A disabled user cannot sign in: not on the web, whether with a password or through the identity
provider, and not with an app token. This also ends what is signed in already, from the next request
on. Nothing is deleted. Once the user is enabled again, the same app tokens work, and so do web
sessions that have not expired in the meantime. Apps report a wrong password while the user is
disabled and keep their data.

| | While the user is disabled |
|---|---|
| What they share with others | Stays. The others can use it as before |
| What others share with them | Stays, they just cannot reach it. New shares are possible |
| A disabled group | Nobody signs in as the group (`alice$group.team`). Members keep using what it owns |
| [WebDAV Push](https://github.com/bitfireAT/webdav-push/) | Messages without content still arrive until the subscription expires |

Shares stay because the others rely on them, and because an account that only owns shared calendars
and that nobody can sign in to is useful by itself. To take something away from the others, end
the share.

### Removing a user

`rustical principals remove <user>` is refused while the user still owns calendars or address
books, also in the trash bin. `--delete-collections` deletes them too, at once and for everyone they
are shared with, with everything others added to them. There is no way back.

It then removes the user's shares, reminders and private items in the calendars of others. What
the user added and did not mark private stays with the owners.

### Upgrading

The database is migrated at the first start. Nothing is shared afterwards, and calendars and items
do not change.

!!! danger "There is no way back without a backup"
    A version without sharing refuses to start on the migrated database. Copy the database before
    you upgrade.

## Known limits

- Sync tells clients the file names of items that are hidden from them or deleted, never their
  content. Someone who shares a calendar can therefore notice that something changed.
- Someone who knows the file name or UID of a hidden item can find out that it exists by adding
  another with the same one, as that is refused.
- The owner's changes are not checked and written in one step. If the owner saves the same item on
  two devices at the same moment, the later one can win without a conflict.
- Clients decide what they do with a refused change. Most show the server's version again, some
  keep an error until the next sync.
- There are no invitations and no notification about a new share.
