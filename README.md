# gkeep

An **unofficial** Rust client for reading Google Keep lists and submitting list
item deletions. It uses an undocumented sync protocol, not the supported Google
Keep API. Google can change it without notice.

**A master token grants broad access to your Google account, not just Keep.**
Use only credentials you're authorized to use. Keep them in a secret store,
out of source control, command lines, logs, and terminal recordings.

## Library

Use Rust 1.95 or newer. The CLI is optional.

```toml
[dependencies]
gkeep = { git = "https://github.com/robert-crandall/gkeep", tag = "v0.1.0" }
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
    if snapshot.skipped_nodes() != 0 {
        eprintln!("Skipped {} undecodable nodes", snapshot.skipped_nodes());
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
read. Individual undecodable nodes are skipped and counted. Treat a nonzero
count as a reason to check the source before acting on missing data.

`snapshot.list(id)` looks up a list by its node ID. To delete items, call
`client.delete_items(&snapshot, list_id, &[item_id]).await?`. The client rejects
the whole batch if any item isn't in that active list. Success means **submitted**,
not confirmed. Fetch again to verify the result. The client refreshes its access
token once on 401 and returns `Error::Api(429)` without waiting or retrying.

For integration tests, use fake credentials and pass two complete loopback URLs:
`Client::new("test", "fake", "device")?.with_endpoints(&auth_url, &changes_url)?`.
The first endpoint receives form posts and the second receives JSON posts.

## CLI

```sh
cargo install --path . --features cli
gkeep token
gkeep lists
```

`gkeep token` **verifies an existing master token**, not a password or browser
cookie. It does not issue a new token. In a private terminal, enter your email,
device ID (blank to generate one), and master token at the hidden prompts. Only
after a successful read does it print `KEEP_EMAIL`, `KEEP_MASTER_TOKEN`,
`KEEP_DEVICE_ID`, and the active list IDs and titles. It won't run with redirected
input or output.

`gkeep lists` reads the three credentials from the environment and prints active
list IDs and titles without printing credentials or writing changes.
