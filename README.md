# gkeep

An **unofficial** Rust client for reading Google Keep lists and checking,
unchecking or deleting items. It uses an undocumented sync protocol, not the supported Google
Keep API. Google can change it without notice.

**A master token grants broad access to your Google account, not just Keep.**
Use only credentials you're authorized to use. Keep them in a secret store,
out of source control, command lines, logs, and terminal recordings.

## Library

Use Rust 1.95 or newer. The CLI is optional.

```toml
[dependencies]
gkeep = { git = "https://github.com/robert-crandall/gkeep", tag = "v0.3.0" }
tokio = { version = "1", features = ["macros", "rt"] }
```

```rust,no_run
use std::env;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut client = gkeep::Client::new(
        &env::var("KEEP_EMAIL")?,
        &env::var("KEEP_MASTER_TOKEN")?,
        &env::var("KEEP_DEVICE_ID")?,
    )?;
    let snapshot = client.fetch().await?;
    if !snapshot.skipped_nodes().is_empty() {
        eprintln!("Skipped {} undecodable nodes", snapshot.skipped_nodes().len());
    }
    for list in snapshot.lists() {
        let remaining = list.items.iter().filter(|item| !item.checked).count();
        println!("{}: {remaining} unchecked", list.title);
    }
    Ok(())
}
```

Each `fetch()` reads the entire account. It follows pagination, applies removals
and updates, and returns only active lists and items. A failed page fails the
read. Unreadable nodes are left out of the lists, and `snapshot.skipped_nodes()`
returns their IDs. They may still exist in Keep, so don't treat them as removed.

`list.last_editor` is the last editor's email, not an item author. Don't log it.
It is `None` if missing or blank. Keep also attributes automated writes to the
reading account, so the client only reports that account when the list's
`updated` and `userEdited` timestamps are both present and identical. Pass
`Client::new` the exact address Keep reports. With an alias, automated writes
look like another person's edits.

`snapshot.list(id)` looks up a list by its node ID. To check and uncheck items,
call `client.set_checked(&snapshot, list_id, &[(a, true), (b, false)]).await?`.
To delete items, call `client.delete_items(&snapshot, list_id, &[item_id]).await?`.
`set_checked` leaves out the text, so it doesn't undo a rename made since the
snapshot. Other fields can still be stale, so fetch right before calling it.
Keep accepts but ignores a check on an item while one indented under it stays
unchecked. Check both in one call. Unchecking an indented item also unchecks its
parent.

Both methods use the first edit for each ID and reject the whole batch if the
snapshot belongs to another account or any item isn't in that active list.
Success means **submitted**,
not confirmed. Fetch again to verify the result. It isn't known whether Keep also
deletes items indented under a deleted one, so check `item.parent_id` first. The client refreshes its access
token once on 401 and returns `Error::Api(429)` without waiting or retrying.

For integration tests, use fake credentials and pass two complete loopback URLs:
`Client::new("test", "fake", "device")?.with_endpoints(&auth_url, &changes_url)?`.
The first endpoint receives form posts and the second receives JSON posts.

## CLI

```sh
cargo install --git https://github.com/robert-crandall/gkeep --tag v0.3.0 --features cli
gkeep token
gkeep lists
```

`gkeep token` gets a new master token. You need one the first time, and again
after you change your Google password. Run it in a private terminal:

1. Enter your email and a device ID. Reuse your current device ID when renewing,
   or leave it blank to generate one.
2. In a private browser window, sign in at
   [Google's embedded setup page](https://accounts.google.com/EmbeddedSetup) and
   click **I agree**. The page then loads forever, which is expected.
3. In the browser's developer tools, copy the `oauth_token` cookie for
   `accounts.google.com`. It starts with `oauth2_4/` and expires within minutes.
4. Paste it at the hidden prompt.

It prints `KEEP_EMAIL`, `KEEP_MASTER_TOKEN`, and `KEEP_DEVICE_ID`, then checks the
token by reading Keep and printing your list IDs and titles. It won't run with
redirected input or output. In code, use `gkeep::exchange_token`.

`gkeep lists` reads the three credentials from the environment and prints active
list IDs and titles without printing credentials or writing changes.
