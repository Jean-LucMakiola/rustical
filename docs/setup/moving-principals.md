# Moving users to other ids

The id of a user is in the addresses of their calendars, in the login of their devices and in
everything they share. `rustical principals move` gives users other ids, for example if the
[identity provider](oidc.md) sent their username so far and is to send an id that never changes
(`claim_userid = "sub"`). Without the move, everybody would get a second, empty account.

## How to

1. Stop RustiCal and copy the database, with the files next to it that end in `-wal` and `-shm`. This
   comes first: every other command of a newer RustiCal, also `rustical principals list`, updates the
   database, and the older one does not start with it any more.
2. Write a list: one user per line, the present id, a tab, the new id.

    ```
    anna	298374928374
    ben	298374928399
    ```

3. Look at what would happen. This changes nothing, not even the version of the database:

    ```sh
    rustical principals move --list users.txt --dry-run
    ```

4. Do it:

    ```sh
    rustical principals move --list users.txt
    ```

5. Change `claim_userid`, and start RustiCal.

`--list -` reads the list from the standard input. For one user:
`rustical principals move anna 298374928374`.

All users in the list are moved, or none if anything is wrong or it is interrupted. It says
everything that is wrong at once. Running it again is safe: who was moved before is skipped.

Moving also updates the database to the version of the command. An older RustiCal does not start with
it afterwards, so going back means using the copy.

## What goes along

Everything: calendars and address books with their contents, trash bin and sync state, birthday
calendars, shares in both directions, who created or deleted what, private items, own alarms, names
and colours, app tokens, groups, the e-mail address and push subscriptions.

A user without a display name gets the old id as the name, because that is what others have seen so
far.

## If the new id exists

- **Without content**, for example because somebody signed in too early: it is replaced. A display name
  it has is used if the user had none, its e-mail address is used, the user is also added to its
  groups, and if it was disabled the user is disabled.
- **With anything in it**: refused, and it says what is there. That includes the trash bin, app tokens,
  a password and shares. RustiCal never merges two users. Delete the one that is not needed with
  `rustical principals remove <id>`, or with `--delete-collections` together with all it has.

## Devices

Devices that are set up keep working and nobody has to do anything. They go on using the old id, and
RustiCal answers them with the same addresses as before for everything of the user and everything
shared with them. If their calendars suddenly had other addresses, some apps would show them twice and
others would delete theirs, with changes that were not uploaded yet.

- New devices use the new id. It is on the profile page, above the app tokens.
- Both work at the same time, also for one device each.
- Devices of others see the new id as the owner of what the user shares with them, and as a member of
  their groups. The addresses of their calendars and address books stay the same.
- Who has the web page open has to sign in again.

### The old id

The old id becomes an alias, and that is all it is: another name for the same user in the addresses
of calendars and address books, and in the login of devices, where the app token still has to be right.

- It does not work on the web page, not even with an app token, not in the admin API or on the command
  line, and nobody can share with it. If it is also the e-mail address of the user, sharing with the
  address works. If it is the address of somebody else, sharing with it is refused.
- **Nobody else can get it as their id.** If the identity provider sends it, because `claim_userid`
  was not changed, the login is refused. It neither opens the moved account nor creates a new one.
- If somebody else has this username at the identity provider later, they have another id and other
  app tokens. With the old address or login they get nowhere.
- `rustical principals list` shows the aliases.
- It ends with the user. To end it earlier, use `rustical principals forget-alias <old id>`. Devices
  that still use it cannot sign in any more.

A user who was moved can be moved again, also back.

### Groups

A group can be moved too, but then devices of its members that find calendars on their own see the
group's calendars at another address, and some take them for new ones. Leave groups where they are if
you can. If you move one that is in `assign_memberships` of the [OIDC settings](oidc.md), change it
there too, or new members are not added any more.
