# Debugging

Set the log level with following environment variables:

```sh
RUST_LOG="debug"
RUST_BACKTRACE=1
```

## What is in the log

Ids of accounts, collections, objects and app tokens, so that a problem can be found. Never what
people are called, write or type: names, e-mail addresses, events, tasks, contacts, names of
calendars, or what somebody enters to sign in or to share. This holds for every level.

- Every message is logged with its spans, and `#[instrument]` puts all arguments into them. The types
  for accounts, collections, shares and objects leave out such fields in their `Debug`. A new field
  of this kind needs `#[debug(skip)]`, a new `#[instrument]` needs `skip` for bodies, headers and
  strings that people type.
- What the parser says about a broken object can quote it. Log `rustical_ical::without_content(&err)`.
- A panic is logged with its place in the code. Its message is only logged if it is fixed text.
  If `RUST_LOG` leaves it out, it goes to stderr.
- Addresses are logged without the query (`?…`).

`test_nothing_of_people_in_the_log` goes through the usual errors and looks for such texts.

The ids of collections and objects are chosen by the app that creates them. Nearly all use random
ones, but an app that makes an id from a title puts this title into the address, and so into the log.

## Traces

RustiCal also supports exporting opentelemetry traces to inspect with tools like [Jaeger](https://www.jaegertracing.io/).
You can export traces to an opentelemetry endpoint via grpc by setting

```toml
[tracing]
endpoint = "grpc://localhost:4317"
```
