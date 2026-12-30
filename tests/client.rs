use std::time::Duration;

use chrono::{DateTime, SubsecRound, Utc};
use gkeep::{Client, Error};
use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path},
};

fn client(server: &MockServer) -> Client {
    Client::new("private-email", "private-master", "private-device")
        .unwrap()
        .with_endpoints(
            &format!("{}/auth", server.uri()),
            &format!("{}/changes", server.uri()),
        )
        .unwrap()
}

async fn login(server: &MockServer, body: &str) {
    Mock::given(method("POST"))
        .and(path("/auth"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .up_to_n_times(1)
        .expect(1)
        .mount(server)
        .await;
}

async fn keep() -> MockServer {
    let server = MockServer::start().await;
    login(&server, "Auth=private-access\n").await;
    server
}

async fn changes(server: &MockServer, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/changes"))
        .respond_with(response)
        .up_to_n_times(1)
        .expect(1)
        .mount(server)
        .await;
}

async fn page(server: &MockServer, body: Value) {
    changes(server, ResponseTemplate::new(200).set_body_json(body)).await;
}

async fn requests(server: &MockServer) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == "/changes")
        .map(|r| r.body_json().unwrap())
        .collect()
}

#[tokio::test]
async fn refreshes_on_unauthorized_then_reuses_the_new_token_for_another_full_read() {
    let server = keep().await;
    login(&server, "Auth=replacement=\r\n").await;
    Mock::given(path("/changes"))
        .and(header("Authorization", "OAuth private-access"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/changes"))
        .and(header("Authorization", "OAuth replacement="))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"toVersion":"last","truncated":false})),
        )
        .expect(2)
        .mount(&server)
        .await;
    let mut client = client(&server);
    client.fetch().await.unwrap();
    client.fetch().await.unwrap();
    for request in requests(&server).await {
        assert!(request.get("targetVersion").is_none());
        assert_eq!(request["nodes"], json!([]));
    }
}

#[tokio::test]
async fn does_not_keep_refreshing_or_wait_for_rate_limits() {
    let server = keep().await;
    login(&server, "Auth=replacement").await;
    page(&server, json!({"error":{"code":401}})).await;
    changes(&server, ResponseTemplate::new(401)).await;
    assert_eq!(client(&server).fetch().await.unwrap_err(), Error::Api(401));
    let server = keep().await;
    changes(
        &server,
        ResponseTemplate::new(429).insert_header("Retry-After", "60"),
    )
    .await;
    let result = tokio::time::timeout(Duration::from_secs(2), client(&server).fetch())
        .await
        .unwrap();
    assert_eq!(result.unwrap_err(), Error::Api(429));
    assert_eq!(requests(&server).await.len(), 1);
}

#[tokio::test]
async fn reports_list_editors_without_exposing_them_in_debug() {
    let server = keep().await;
    page(
        &server,
        json!({"toVersion":"1","truncated":false,"nodes":[
            {"id":"other","type":"LIST","parentId":"root","lastModifierEmail":"sam@example.org",
             "timestamps":{"updated":"t2","userEdited":"t1"}},
            {"id":"self","type":"LIST","parentId":"root","lastModifierEmail":"PRIVATE-EMAIL",
             "timestamps":{"updated":"t","userEdited":"t"}},
            {"id":"api","type":"LIST","parentId":"root","lastModifierEmail":"PRIVATE-EMAIL",
             "timestamps":{"updated":"t2","userEdited":"t1"}},
            {"id":"partial","type":"LIST","parentId":"root","lastModifierEmail":"private-email",
             "timestamps":{"userEdited":"t"}},
            {"id":"updated-only","type":"LIST","parentId":"root","lastModifierEmail":"private-email",
             "timestamps":{"updated":"t"}},
            {"id":"blank-times","type":"LIST","parentId":"root","lastModifierEmail":"private-email",
             "timestamps":{"updated":" ","userEdited":" "}},
            {"id":"unknown","type":"LIST","parentId":"root","lastModifierEmail":"private-email"},
            {"id":"odd","type":"LIST","parentId":"root","lastModifierEmail":42},
            {"id":"missing","type":"LIST","parentId":"root"},
            {"id":"blank","type":"LIST","parentId":"root","lastModifierEmail":"  "}
        ]}),
    )
    .await;
    let mut client = Client::new(" private-email ", "private-master", "private-device")
        .unwrap()
        .with_endpoints(
            &format!("{}/auth", server.uri()),
            &format!("{}/changes", server.uri()),
        )
        .unwrap();
    let snapshot = client.fetch().await.unwrap();
    let editor = |id| snapshot.list(id).unwrap().last_editor.as_deref();
    assert_eq!(editor("other"), Some("sam@example.org"));
    assert_eq!(editor("self"), Some("PRIVATE-EMAIL"));
    for id in [
        "api",
        "partial",
        "updated-only",
        "blank-times",
        "unknown",
        "odd",
        "missing",
        "blank",
    ] {
        assert_eq!(editor(id), None);
    }
    let debug = format!("{snapshot:?}").to_lowercase();
    assert!(!debug.contains("sam@example.org") && !debug.contains("private-email"));
}

#[tokio::test]
async fn attaches_items_after_pagination_and_discards_superseded_nodes() {
    let server = keep().await;
    page(
        &server,
        json!({"toVersion":"next","truncated":true,"nodes":[
            {"id":"before","parentId":"active","type":"LIST_ITEM","text":"first"},
            {"id":"changed","parentId":"old","type":"LIST_ITEM","text":"outdated"},
            {"id":"gone","parentId":"active","type":"LIST_ITEM"},
            {"id":"sparse","parentId":"active","type":"LIST_ITEM","text":"kept","checked":true},
            {"id":"old","parentId":"root","type":"LIST"},
            {"id":"broken","parentId":"active","type":"LIST_ITEM","text":"stale"}
        ]}),
    )
    .await;
    changes(&server, ResponseTemplate::new(200).set_body_string(r#"{
        "toVersion":"final","truncated":false,"nodes":[
            {"id":"active","parentId":"root","type":"LIST","title":"Example",
             "timestamps":{"deleted":"1970-01-01T00:00:00.000Z","trashed":"1970-01-01T00:00:00"}},
            {"id":"gone"},{"id":"old"},
            {"id":"broken","parentId":"active","type":"LIST_ITEM","text":"\ud800"},
            {"id":"malformed","parentId":"active","type":"LIST_ITEM","checked":"true"},
            {"id":"changed","parentId":"active","type":"LIST_ITEM","text":"fresh","checked":true},
            {"id":"deleted-item","parentId":"active","type":"LIST_ITEM","timestamps":{"deleted":"2025-01-01T00:00:00Z"}},
            {"id":"trash","parentId":"root","type":"LIST","timestamps":{"trashed":"2025-01-01T00:00:00Z"}},
            {"id":"deleted","parentId":"root","type":"LIST","timestamps":{"deleted":"2025-01-01T00:00:00Z"}},
            {"id":"sparse","parentId":"active","type":"LIST_ITEM"},
            {"id":"bad-parent","parentId":"active","type":"LIST_ITEM","superListItemId":42},
            {"id":"bad-list","parentId":"root","type":"LIST","title":42},
            {"id":"in-bad-list","parentId":"bad-list","type":"LIST_ITEM","text":"fine"},
            {"id":"bad-time","parentId":"active","type":"LIST_ITEM","timestamps":{"deleted":"soon"}},
            {"id":"\udfff","parentId":"active","type":"LIST_ITEM"},
            {"id":"note","parentId":"root","type":"NOTE"}
        ]}"#)).await;
    let snapshot = client(&server).fetch().await.unwrap();
    let mut skipped = snapshot.skipped_nodes().to_vec();
    skipped.sort();
    let named = [
        "bad-list",
        "bad-parent",
        "bad-time",
        "broken",
        "in-bad-list",
        "malformed",
    ]
    .map(|id| Some(id.to_owned()));
    assert_eq!(skipped, [&[None], &named[..]].concat());
    for id in ["missing", "old", "trash", "deleted", "note", "before"] {
        assert!(snapshot.list(id).is_none());
    }
    assert_eq!(snapshot.lists().count(), 1);
    let list = snapshot.list("active").unwrap();
    assert_eq!(list.title, "Example");
    let mut items: Vec<_> = list
        .items
        .iter()
        .map(|i| (i.id.as_str(), i.text.as_str(), i.checked))
        .collect();
    items.sort();
    assert_eq!(
        items,
        [
            ("before", "first", false),
            ("changed", "fresh", true),
            ("sparse", "kept", false)
        ]
    );
    let reads = requests(&server).await;
    assert!(reads[0].get("targetVersion").is_none());
    assert_eq!(reads[1]["targetVersion"], "next");
}

#[tokio::test]
async fn never_returns_a_partial_snapshot_on_sync_errors() {
    for bad_page in [
        json!({"toVersion":"end","truncated":false,"forceFullResync":true}),
        json!({"toVersion":"end","truncated":false,"upgradeRecommended":true}),
        json!({"toVersion":"end","truncated":false,"nodes":[{"id":"item","mergeConflict":{}}]}),
        json!({"truncated":false}),
        json!({"toVersion":"end"}),
        json!({"toVersion":"next","truncated":true}),
    ] {
        let server = keep().await;
        page(
            &server,
            json!({"toVersion":"next","truncated":true,"nodes":[
                {"id":"partial","type":"LIST","parentId":"root"}
            ]}),
        )
        .await;
        page(&server, bad_page).await;
        assert_eq!(client(&server).fetch().await.unwrap_err(), Error::Protocol);
    }
}

#[tokio::test]
async fn deletes_only_the_requested_items_using_the_final_wire_data_and_version() {
    let server = keep().await;
    page(
        &server,
        json!({"toVersion":"first","truncated":true,"nodes":[
            {"id":"list","type":"LIST","parentId":"root"},
            {"id":"other","type":"LIST","parentId":"root"},
            {"id":"foreign","type":"LIST_ITEM","parentId":"other"},
            {"id":"item","type":"LIST_ITEM","parentId":"list","text":"outdated"}
        ]}),
    )
    .await;
    let mut item = json!({
        "id":"item","kind":"notes#node","type":"LIST_ITEM","parentId":"list",
        "text":"current","checked":true,"sortValue":"-12","nodeSettings":{"newListItemPlacement":"TOP"},
        "annotationsGroup":{"annotations":[]},"parentServerId":"parent","serverId":"server",
        "timestamps":{"created":"2024-01-01T00:00:00Z","updated":"2024-01-02T00:00:00Z","kind":"notes#timestamps"}
    });
    let mut nested = json!({
        "id":"child","type":"LIST_ITEM","parentId":"list","baseVersion":"7",
        "superListItemId":"item","checked":false,"text":"nested","timestamps":{}
    });
    page(
        &server,
        json!({"toVersion":"latest","truncated":false,"nodes":[item,nested]}),
    )
    .await;
    page(&server, json!({"toVersion":"ack","truncated":true})).await;
    let mut client = client(&server);
    let snapshot = client.fetch().await.unwrap();
    let parents = snapshot.list("list").unwrap().items.iter();
    let parents: Vec<_> = parents
        .map(|i| (i.id.as_str(), i.parent_id.as_deref()))
        .collect();
    assert_eq!(parents, [("child", Some("item")), ("item", None)]);
    for invalid in ["foreign", "missing", "list"] {
        assert_eq!(
            client
                .delete_items(&snapshot, "list", &["item", invalid])
                .await,
            Err(Error::Protocol)
        );
    }
    let mut other = Client::new("someone-else", "fake", "device")
        .unwrap()
        .with_endpoints(
            &format!("{}/auth", server.uri()),
            &format!("{}/changes", server.uri()),
        )
        .unwrap();
    assert_eq!(
        other.delete_items(&snapshot, "list", &["item"]).await,
        Err(Error::Protocol)
    );
    assert_eq!(requests(&server).await.len(), 2);
    // The wire format only keeps microseconds.
    let start = Utc::now().trunc_subsecs(6);
    client
        .delete_items(&snapshot, "list", &["item", "child"])
        .await
        .unwrap();
    let end = Utc::now();
    let sent = requests(&server).await;
    assert_eq!(sent.len(), 3);
    let upload = &sent[2];
    assert_eq!(upload["targetVersion"], "latest");
    for (i, expected) in [&mut item, &mut nested].into_iter().enumerate() {
        let deleted = &upload["nodes"][i]["timestamps"]["deleted"];
        let time = DateTime::parse_from_rfc3339(deleted.as_str().unwrap())
            .unwrap()
            .to_utc();
        assert!((start..=end).contains(&time));
        expected["timestamps"]["deleted"] = deleted.clone();
        expected["parentServerId"] = Value::Null;
    }
    assert_eq!(upload["nodes"], json!([item, nested]));
    page(
        &server,
        json!({"toVersion":"new","truncated":false,"nodes":[{"id":"item","mergeConflict":true}]}),
    )
    .await;
    assert_eq!(
        client.delete_items(&snapshot, "list", &["item"]).await,
        Err(Error::Protocol)
    );
}

#[tokio::test]
async fn checks_and_unchecks_only_items_from_the_snapshots_list_and_account() {
    let server = keep().await;
    let mut a = json!({"id":"a","type":"LIST_ITEM","parentId":"list","text":"nested",
        "superListItemId":"b","baseVersion":"7","parentServerId":"parent","sortValue":"1",
        "timestamps":{"created":"2024-01-01T00:00:00Z","updated":"2024-01-02T00:00:00Z",
            "userEdited":"2024-01-02T00:00:00Z"}});
    let mut b =
        json!({"id":"b","type":"LIST_ITEM","parentId":"list","text":"parent","checked":true});
    let mut c = json!({"id":"c","type":"LIST_ITEM","parentId":"list","checked":true});
    let unrequested = json!({"id":"d","type":"LIST_ITEM","parentId":"list","superListItemId":"b"});
    let mut update = a.clone();
    update.as_object_mut().unwrap().remove("timestamps");
    page(
        &server,
        json!({"toVersion":"first","truncated":true,"nodes":[a]}),
    )
    .await;
    page(
        &server,
        json!({"toVersion":"latest","truncated":false,"nodes":[
            {"id":"list","type":"LIST","parentId":"root"},
            {"id":"other","type":"LIST","parentId":"root"},
            {"id":"foreign","type":"LIST_ITEM","parentId":"other"},update,b,c,unrequested
        ]}),
    )
    .await;
    let mut client = client(&server);
    let snapshot = client.fetch().await.unwrap();
    let mut other = Client::new("someone-else", "fake", "device")
        .unwrap()
        .with_endpoints(
            &format!("{}/auth", server.uri()),
            &format!("{}/changes", server.uri()),
        )
        .unwrap();
    assert_eq!(
        other.set_checked(&snapshot, "list", &[("a", true)]).await,
        Err(Error::Protocol)
    );
    assert_eq!(
        client
            .set_checked(&snapshot, "list", &[("a", true), ("foreign", false)])
            .await,
        Err(Error::Protocol)
    );
    client.set_checked(&snapshot, "list", &[]).await.unwrap();
    assert_eq!(requests(&server).await.len(), 2);
    page(&server, json!({"toVersion":"ack","truncated":false})).await;
    let start = Utc::now().trunc_subsecs(6);
    client
        .set_checked(
            &snapshot,
            "list",
            &[("a", true), ("b", false), ("c", true), ("a", false)],
        )
        .await
        .unwrap();
    let sent = requests(&server).await;
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[2]["targetVersion"], "latest");
    let nodes = &sent[2]["nodes"];
    for (i, expected) in [&mut a, &mut b, &mut c].into_iter().enumerate() {
        let updated = &nodes[i]["timestamps"]["updated"];
        let time = DateTime::parse_from_rfc3339(updated.as_str().unwrap())
            .unwrap()
            .to_utc();
        assert!((start..=Utc::now()).contains(&time));
        expected["checked"] = json!(i != 1);
        expected["timestamps"]["updated"] = updated.clone();
        expected["timestamps"]["userEdited"] = updated.clone();
        expected["parentServerId"] = Value::Null;
        expected.as_object_mut().unwrap().remove("text");
    }
    assert_eq!(nodes, &json!([a, b, c]));
    page(
        &server,
        json!({"toVersion":"new","truncated":false,"nodes":[{"id":"a","mergeConflict":true}]}),
    )
    .await;
    assert_eq!(
        client.set_checked(&snapshot, "list", &[("a", true)]).await,
        Err(Error::Protocol)
    );
}

#[tokio::test]
async fn never_follows_redirects_or_discloses_login_and_response_data() {
    let server = keep().await;
    let mut client = client(&server);
    changes(
        &server,
        ResponseTemplate::new(307)
            .insert_header(
                "Location",
                format!("{}/private-destination", server.uri()).as_str(),
            )
            .set_body_string("private-body"),
    )
    .await;
    let redirect = client.fetch().await.unwrap_err();
    assert_eq!(redirect, Error::Api(307));
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
    page(
        &server,
        json!({"toVersion":"private-version","truncated":false,"nodes":[
            {"id":"private-list","type":"LIST","parentId":"root","title":"private-title"}
        ]}),
    )
    .await;
    let snapshot = client.fetch().await.unwrap();
    for code in ["BadAuthentication", "privateServerText"] {
        let auth = MockServer::start().await;
        login(&auth, &format!("Error={code}\nInfo=private-body")).await;
        let error = self::client(&auth).fetch().await.unwrap_err();
        if code == "BadAuthentication" {
            assert_eq!(error, Error::Login("BadAuthentication"));
        } else {
            assert!(matches!(error, Error::Login(_)));
        }
        let output = format!("{error:?} {error} {redirect:?} {redirect} {client:?} {snapshot:?}");
        assert!(!output.contains("private"));
    }
}

#[test]
fn test_endpoints_must_be_loopback() {
    let local = "http://localhost:1/";
    for remote in [
        "https://example.com/",
        "http://localhost.example.com/",
        "nonsense",
    ] {
        for (auth, changes) in [(remote, local), (local, remote)] {
            let client = Client::new("me", "fake", "device").unwrap();
            assert_eq!(
                client.with_endpoints(auth, changes).unwrap_err(),
                Error::Protocol
            );
        }
    }
}
