//! End-to-end tests: a broker, services and clients in one process, on
//! ephemeral loopback ports, over every transport.

mod common;

use std::time::Duration;

use nsm::config::BrokerPolicy;
use nsm::net::Transport;
use nsm::ops::{StoreKey, StoreOp, Stored};
use nsm::protocol::{Key, Message, PartyId, RegToken, ServiceHandle};
use nsm::{Error, ops};

use common::{Cluster, Party, TRANSPORTS};

const DEADLINE: Duration = Duration::from_secs(20);

async fn with_deadline<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(DEADLINE, f)
        .await
        .expect("test exceeded its deadline")
}

#[tokio::test]
async fn publish_then_claim_pairs_over_every_transport() {
    for &t in TRANSPORTS {
        with_deadline(async {
            let c = Cluster::start(t).await;
            let service = c.publish(42, 9000).await;
            let client = c.claim(42).await;
            let handle = client.service().expect("paired");
            assert_eq!(handle.id, service.id());
            assert_eq!(handle.service_port, 9000);
            assert!(
                serde_json::to_value(&handle).unwrap().get("key").is_none(),
                "a handle must not carry the rendezvous key"
            );
            assert_eq!(c.broker().snapshot().len(), 2, "{t:?}");
            c.stop().await;
        })
        .await;
    }
}

#[tokio::test]
async fn two_services_two_clients_are_paired_distinctly() {
    with_deadline(async {
        let c = Cluster::start(Transport::Tcp).await;
        let s1 = c.publish(7, 9001).await;
        let s2 = c.publish(7, 9002).await;
        let c1 = c.claim(7).await;
        let c2 = c.claim(7).await;
        let mut got = vec![
            c1.service().unwrap().service_port,
            c2.service().unwrap().service_port,
        ];
        got.sort_unstable();
        assert_eq!(got, vec![9001, 9002]);
        // A third client finds nothing free.
        let err = c.try_claim(7).await.unwrap_err();
        assert!(matches!(err, Error::Rejected(_)), "{err}");
        drop((s1, s2));
        c.stop().await;
    })
    .await;
}

#[tokio::test]
async fn claim_for_unknown_key_is_rejected() {
    with_deadline(async {
        let c = Cluster::start(Transport::Http).await;
        let err = c.try_claim(999).await.unwrap_err();
        assert!(
            matches!(err, Error::Rejected(ref r) if r.contains("999")),
            "{err}"
        );
        c.stop().await;
    })
    .await;
}

#[tokio::test]
async fn heartbeats_keep_parties_alive() {
    for &t in TRANSPORTS {
        with_deadline(async {
            let c = Cluster::start(t).await;
            let _service = c.publish(1, 9000).await;
            let _client = c.claim(1).await;
            tokio::time::sleep(c.timing().detection_window() * 2).await;
            let snap = c.broker().snapshot();
            assert_eq!(snap.len(), 2, "{t:?}: {snap:?}");
            assert!(snap.iter().all(|p| p.failures == 0), "{t:?}: {snap:?}");
            c.stop().await;
        })
        .await;
    }
}

#[tokio::test]
async fn dead_service_is_removed_and_its_client_repaired() {
    with_deadline(async {
        let c = Cluster::start(Transport::Tcp).await;
        let s1 = c.publish(5, 9001).await;
        let s2 = c.publish(5, 9002).await;
        let client = c.claim(5).await;
        let first = client.service().unwrap();
        assert_eq!(first.id, s1.id(), "lowest id first");
        let mut pairings = client.pairings();
        assert_eq!(pairings.borrow_and_update().clone(), Some(first.clone()));

        // Kill the first service without telling the broker.
        c.kill(s1).await;
        c.wait_until(|snap| !snap.iter().any(|p| p.id == first.id))
            .await;

        // The client learns its new service on the next heartbeat; the
        // pairing receiver wakes up with it.
        pairings.changed().await.unwrap();
        let repaired = pairings.borrow_and_update().clone();
        assert_eq!(repaired.map(|h| h.id), Some(s2.id()));
        assert_eq!(client.service().map(|h| h.id), Some(s2.id()));
        let collected = ops::collect(&client.bound(), c.net()).await.unwrap();
        assert!(
            matches!(
                &collected,
                ops::Collected::Client { service: Some(h), .. } if h.id == s2.id()
            ),
            "{collected:?}"
        );
        c.stop().await;
    })
    .await;
}

#[tokio::test]
async fn client_without_replacement_is_removed_and_its_session_ends() {
    with_deadline(async {
        let c = Cluster::start(Transport::Tcp).await;
        let s = c.publish(6, 9001).await;
        let client = c.claim(6).await;
        let client_id = client.id();
        let run = tokio::spawn(client.into_session().run());
        c.kill(s).await;
        c.wait_until(|snap| snap.is_empty()).await;
        // Nobody heartbeats the client any more, so its watchdog fires.
        let outcome = run.await.unwrap();
        assert!(
            matches!(outcome, Err(Error::BrokerLost(_))),
            "{outcome:?} ({client_id})"
        );
        c.stop().await;
    })
    .await;
}

#[tokio::test]
async fn text_flows_both_ways_and_collect_reads_it() {
    for &t in TRANSPORTS {
        with_deadline(async {
            let c = Cluster::start(t).await;
            let service = c.publish(3, 9000).await;
            let client = c.claim(3).await;
            ops::send(&client.bound(), "job 17".into(), c.net())
                .await
                .unwrap();
            c.wait_until_true(|| service.state().inbox().is_some())
                .await;
            let got = ops::collect(&service.bound(), c.net()).await.unwrap();
            assert_eq!(
                got,
                ops::Collected::Service {
                    text: Some("job 17".into())
                },
                "{t:?}"
            );
            // And back: the service answers the client holding it.
            ops::send(&service.bound(), "ready".into(), c.net())
                .await
                .unwrap();
            c.wait_until_true(|| client.state().inbox().is_some()).await;
            let got = ops::collect(&client.bound(), c.net()).await.unwrap();
            assert_eq!(
                got,
                ops::Collected::Client {
                    service: client.service(),
                    text: Some("ready".into())
                },
                "{t:?}"
            );
            c.stop().await;
        })
        .await;
    }
}

#[tokio::test]
async fn send_to_an_unclaimed_service_is_refused() {
    with_deadline(async {
        let c = Cluster::start(Transport::Tcp).await;
        let service = c.publish(11, 9000).await;
        let err = ops::send(&service.bound(), "x".into(), c.net())
            .await
            .unwrap_err();
        assert!(
            matches!(&err, Error::Rejected(reason) if reason.contains("not claimed")),
            "{err}"
        );
        c.stop().await;
    })
    .await;
}

#[tokio::test]
async fn ping_mode_parties_stay_alive_and_receive_pending_items() {
    with_deadline(async {
        let c = Cluster::start(Transport::Http).await;
        let service = c.publish_ping(8, 9000).await;
        let client = c.claim_ping(8).await;
        let service_run = c.spawn_run(&service);
        let client_run = c.spawn_run(&client);
        tokio::time::sleep(c.timing().ping_staleness * 2).await;
        assert_eq!(c.broker().snapshot().len(), 2);
        ops::send(&client.bound(), "via ping".into(), c.net())
            .await
            .unwrap();
        c.wait_until_true(|| service.state().inbox().is_some())
            .await;
        assert_eq!(service.state().inbox().as_deref(), Some("via ping"));
        ops::send(&service.bound(), "back via ping".into(), c.net())
            .await
            .unwrap();
        c.wait_until_true(|| client.state().inbox().is_some()).await;
        assert_eq!(client.state().inbox().as_deref(), Some("back via ping"));
        c.stop().await;
        // With the broker gone the pinging parties give up.
        assert!(matches!(
            service_run.await.unwrap(),
            Err(Error::BrokerLost(_))
        ));
        assert!(matches!(
            client_run.await.unwrap(),
            Err(Error::BrokerLost(_))
        ));
    })
    .await;
}

#[tokio::test]
async fn silent_ping_party_is_swept() {
    with_deadline(async {
        let c = Cluster::start(Transport::Tcp).await;
        let service = c.publish_ping(9, 9000).await;
        // Never run the session, so no pings are sent.
        c.wait_until(|snap| snap.is_empty()).await;
        drop(service);
        c.stop().await;
    })
    .await;
}

#[tokio::test]
async fn broker_shutdown_ends_party_sessions_with_broker_lost() {
    with_deadline(async {
        let c = Cluster::start(Transport::Tcp).await;
        let service = c.publish(4, 9000).await;
        let run = c.spawn_run(&service);
        c.stop().await;
        assert!(matches!(run.await.unwrap(), Err(Error::BrokerLost(_))));
    })
    .await;
}

#[tokio::test]
async fn garbage_does_not_take_the_broker_down() {
    with_deadline(async {
        let c = Cluster::start(Transport::Tcp).await;
        let addr = c.broker_addr().resolve().await.unwrap();
        for _ in 0..3 {
            use tokio::io::AsyncWriteExt;
            let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
            let _ = s.write_all(&[0xff, 0xff, 0xff, 0xff, b'x']).await;
            drop(s);
            let s = tokio::net::TcpStream::connect(addr).await.unwrap();
            drop(s); // connect-and-close, the classic health probe
        }
        let service = c.publish(2, 9000).await;
        assert_eq!(service.id(), PartyId(1));
        c.stop().await;
    })
    .await;
}

#[tokio::test]
async fn per_host_registration_cap_is_enforced() {
    with_deadline(async {
        let c = Cluster::start_with(
            Transport::Tcp,
            BrokerPolicy {
                max_registrations_per_host: 2,
                ..BrokerPolicy::default()
            },
        )
        .await;
        let _s1 = c.publish(1, 9001).await;
        let _s2 = c.publish(1, 9002).await;
        let err = c.try_claim(1).await.unwrap_err();
        assert!(
            matches!(err, Error::Rejected(ref r) if r.contains("too many")),
            "{err}"
        );
        c.stop().await;
    })
    .await;
}

fn wrong_token() -> RegToken {
    RegToken::from_bytes([0xee; 16])
}

#[tokio::test]
async fn ping_and_deliver_require_the_registration_token() {
    with_deadline(async {
        let c = Cluster::start(Transport::Tcp).await;
        let raw = c.raw_client();
        let broker = c.broker_addr();
        let two_sided = c.publish(1, 9001).await;
        let pinger = c.publish_ping(2, 9002).await;
        let client = c.claim(1).await;
        assert_eq!(client.service().unwrap().id, two_sided.id());

        // Ping: wrong token and unknown id are indistinguishable refusals.
        let bad = raw
            .call(
                &broker,
                Message::Ping {
                    id: pinger.id(),
                    token: wrong_token(),
                },
            )
            .await
            .unwrap();
        let unknown = raw
            .call(
                &broker,
                Message::Ping {
                    id: PartyId(999),
                    token: wrong_token(),
                },
            )
            .await
            .unwrap();
        assert!(matches!(bad, Message::Nack { .. }), "{bad:?}");
        assert_eq!(bad, unknown);
        // A two-sided party cannot be pinged on, even with its own token.
        let reply = raw
            .call(
                &broker,
                Message::Ping {
                    id: two_sided.id(),
                    token: two_sided.token(),
                },
            )
            .await
            .unwrap();
        assert!(matches!(reply, Message::Nack { .. }), "{reply:?}");
        // The ping-mode party with its token gets a heartbeat carrying it.
        let reply = raw
            .call(
                &broker,
                Message::Ping {
                    id: pinger.id(),
                    token: pinger.token(),
                },
            )
            .await
            .unwrap();
        assert!(
            matches!(reply, Message::Heartbeat { token, .. } if token == pinger.token()),
            "{reply:?}"
        );

        // Deliver: needs the sender's own token and a peer to deliver to.
        let deliver = |from, token| Message::Deliver {
            from,
            token,
            text: "injected".into(),
        };
        for (from, token) in [
            (client.id(), wrong_token()),
            (pinger.id(), wrong_token()),
            // The right token, but nobody holds this service.
            (pinger.id(), pinger.token()),
        ] {
            let reply = raw.call(&broker, deliver(from, token)).await.unwrap();
            assert!(matches!(reply, Message::Nack { .. }), "{reply:?}");
        }
        // The paired client and the service it holds can both deliver.
        for (from, token) in [
            (client.id(), client.token()),
            (two_sided.id(), two_sided.token()),
        ] {
            assert_eq!(
                raw.call(&broker, deliver(from, token)).await.unwrap(),
                Message::Delivered,
                "{from}"
            );
        }
        c.stop().await;
    })
    .await;
}

#[tokio::test]
async fn forged_heartbeats_are_ignored_by_parties() {
    with_deadline(async {
        let c = Cluster::start(Transport::Tcp).await;
        let raw = c.raw_client();
        let service = c.publish(1, 9001).await;
        let client = c.claim(1).await;
        let paired = client.service().unwrap();
        let bogus = ServiceHandle {
            id: PartyId(999),
            host: "attacker".into(),
            service_port: 1,
        };
        let forged = Message::Heartbeat {
            token: wrong_token(),
            inbox: Some("planted".into()),
            service: Some(bogus.clone()),
        };
        let reply = raw.call(&client.bound(), forged.clone()).await.unwrap();
        assert!(matches!(reply, Message::Nack { .. }), "{reply:?}");
        assert_eq!(client.service(), Some(paired.clone()));
        let reply = raw.call(&service.bound(), forged).await.unwrap();
        assert!(matches!(reply, Message::Nack { .. }), "{reply:?}");
        assert_eq!(service.state().inbox(), None);
        // The real broker keeps working: a send still lands on the service.
        ops::send(&client.bound(), "genuine".into(), c.net())
            .await
            .unwrap();
        c.wait_until_true(|| service.state().inbox().is_some())
            .await;
        assert_eq!(service.state().inbox().as_deref(), Some("genuine"));
        assert_eq!(client.service(), Some(paired));
        c.stop().await;
    })
    .await;
}

#[tokio::test]
async fn control_plane_enforces_its_bearer_token() {
    with_deadline(async {
        // No Cluster here, so nothing else has installed the crypto provider
        // that reqwest needs; under nextest every test is its own process.
        nsm::tls::install_default_provider();
        let shutdown = tokio_util::sync::CancellationToken::new();
        let control = nsm::rest::serve(
            nsm::rest::ServeOpts {
                bind: "127.0.0.1:0".parse().unwrap(),
                token: Some("s3cret".into()),
                net: nsm::ops::NetOpts::default(),
            },
            shutdown.clone(),
        )
        .await
        .unwrap();
        let url = format!("http://{}/v1/jobs", control.local_addr());
        let http = reqwest::Client::new();
        assert_eq!(http.get(&url).send().await.unwrap().status(), 401);
        assert_eq!(
            http.get(&url)
                .bearer_auth("wrong")
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
        assert_eq!(
            http.get(&url)
                .bearer_auth("s3cret")
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        control.shutdown().await;
    })
    .await;
}

// ----- the shared store ------------------------------------------------------

fn store_key(text: &str) -> StoreKey {
    text.parse()
        .unwrap_or_else(|e| panic!("{text:?} is not a store key: {e}"))
}

fn get(key: &str) -> StoreOp {
    StoreOp::Get {
        key: store_key(key),
    }
}

fn put(key: &str, value: &str) -> StoreOp {
    StoreOp::Put {
        key: store_key(key),
        value: value.into(),
        if_version: None,
    }
}

fn delete(key: &str) -> StoreOp {
    StoreOp::Delete {
        key: store_key(key),
        if_version: None,
    }
}

/// Apply `op` through `party` and expect an answer.
async fn store(c: &Cluster, party: &Party, op: StoreOp) -> Stored {
    let kind = op.kind();
    ops::store(&party.bound(), op, c.net())
        .await
        .unwrap_or_else(|e| panic!("store {kind} through {}: {e}", party.id()))
}

/// The value and version of `key` in a reply, when it carries one.
fn value_of(stored: &Stored, key: &str) -> Option<(String, u64)> {
    stored
        .get(&store_key(key))
        .map(|e| (e.value.clone(), e.version))
}

/// A list reply without the broker's own `nsm_` entries: the stored ones.
fn stored_only(mut reply: Stored) -> Stored {
    reply.entries.retain(|e| !e.key.is_reserved());
    reply
}

#[tokio::test]
async fn store_is_shared_by_a_client_and_its_service() {
    for &t in TRANSPORTS {
        with_deadline(async {
            let c = Cluster::start(t).await;
            let service = c.publish(3, 9000).await;
            let client = c.claim(3).await;
            let owner = Some(client.id());

            // The client writes; the service reads the same entry.
            let written = store(&c, &client, put("step", "5")).await;
            assert_eq!(written.client, owner, "{t:?}");
            let (value, v1) = value_of(&written, "step").expect("the entry as written");
            assert_eq!(value, "5", "{t:?}");
            assert_eq!(written.revision, v1, "{t:?}");
            let read = store(&c, &service, get("step")).await;
            assert_eq!(read, written, "{t:?}: the service reads the client's write");

            // The service writes, text with a newline and quotes and an
            // empty value included; the client lists everything.
            let multiline = "/scratch/in.h5\n\"second line\"";
            let second = store(&c, &service, put("input/path", multiline)).await;
            assert_eq!(second.client, owner, "{t:?}: the service names its client");
            let (_, v2) = value_of(&second, "input/path").unwrap();
            let third = store(&c, &service, put("ready", "")).await;
            let (_, v3) = value_of(&third, "ready").unwrap();
            assert!(v1 < v2 && v2 < v3, "{t:?}: {v1} {v2} {v3}");
            let listed = stored_only(store(&c, &client, StoreOp::List).await);
            assert_eq!(listed.client, owner, "{t:?}");
            assert_eq!(listed.revision, v3, "{t:?}");
            assert_eq!(
                listed.keys().map(|k| k.as_str()).collect::<Vec<_>>(),
                ["input/path", "ready", "step"],
                "{t:?}"
            );
            assert_eq!(
                value_of(&listed, "input/path"),
                Some((multiline.to_owned(), v2)),
                "{t:?}: the value arrives verbatim"
            );
            assert_eq!(value_of(&listed, "ready"), Some((String::new(), v3)));

            // Deleting at the service removes it for the client.
            let removed = store(&c, &service, delete("step")).await;
            assert_eq!(value_of(&removed, "step"), Some(("5".to_owned(), v1)));
            assert!(removed.revision > v3, "{t:?}: a delete is a write");
            let gone = store(&c, &client, get("step")).await;
            assert!(gone.entries.is_empty(), "{t:?}: {gone:?}");
            assert_eq!(gone.client, owner, "{t:?}");

            // A key never set: an answer with no entry, not a failure; a
            // delete of it succeeds and takes no version.
            let unset = store(&c, &client, get("missing")).await;
            assert!(unset.entries.is_empty(), "{t:?}: {unset:?}");
            assert_eq!(unset.client, owner, "{t:?}");
            let noop = store(&c, &service, delete("missing")).await;
            assert!(noop.entries.is_empty(), "{t:?}: {noop:?}");
            assert_eq!(noop.revision, removed.revision, "{t:?}");
            c.stop().await;
        })
        .await;
    }
}

#[tokio::test]
async fn store_survives_a_repairing() {
    with_deadline(async {
        let c = Cluster::start(Transport::Tcp).await;
        let s1 = c.publish(5, 9001).await;
        let s2 = c.publish(5, 9002).await;
        let client = c.claim(5).await;
        assert_eq!(client.service().map(|h| h.id), Some(s1.id()));
        let mut pairings = client.pairings();
        pairings.borrow_and_update();

        let by_client = store(&c, &client, put("from-client", "c")).await;
        let by_first = store(&c, &s1, put("from-first", "a")).await;
        let earlier = by_first.revision;
        assert!(by_client.revision < earlier);

        // The first service dies; the client is re-paired with the second.
        c.kill(s1).await;
        while pairings.borrow_and_update().as_ref().map(|h| h.id) != Some(s2.id()) {
            pairings.changed().await.unwrap();
        }

        // The replacement reads every earlier write, the dead service's
        // included, under the same client.
        let listed = stored_only(store(&c, &s2, StoreOp::List).await);
        assert_eq!(listed.client, Some(client.id()));
        assert_eq!(listed.revision, earlier);
        assert_eq!(listed.entries, {
            let mut all = [by_client.entries, by_first.entries].concat();
            all.sort_by(|a, b| a.key.cmp(&b.key));
            all
        });
        // Its own write continues the numbering.
        let own = store(&c, &s2, put("from-second", "b")).await;
        let (_, version) = value_of(&own, "from-second").unwrap();
        assert!(
            listed.entries.iter().all(|e| e.version < version),
            "{version} after {listed:?}"
        );
        assert_eq!(own.client, Some(client.id()));
        let seen_by_client = store(&c, &client, get("from-second")).await;
        assert_eq!(seen_by_client.entries, own.entries);
        c.stop().await;
    })
    .await;
}

#[tokio::test]
async fn store_is_dropped_with_its_client_and_the_next_claim_starts_empty() {
    with_deadline(async {
        let c = Cluster::start(Transport::Tcp).await;
        let service = c.publish(6, 9000).await;
        let first = c.claim(6).await;
        let first_id = first.id();
        store(&c, &first, put("step", "5")).await;
        assert!(
            value_of(&store(&c, &service, get("step")).await, "step").is_some(),
            "the service reads its client's write"
        );

        // The client dies: its registration and its store go with it, and
        // the service is free again.
        c.kill(first).await;
        c.wait_until(|snap| {
            !snap.iter().any(|p| p.id == first_id)
                && snap
                    .iter()
                    .any(|p| p.id == service.id() && p.paired_with.is_none())
        })
        .await;
        let orphaned = stored_only(store(&c, &service, StoreOp::List).await);
        assert_eq!(orphaned.client, None, "{orphaned:?}");
        assert!(orphaned.entries.is_empty(), "{orphaned:?}");

        // The next claim starts empty, under a new client id.
        let second = c.claim(6).await;
        assert_eq!(second.service().map(|h| h.id), Some(service.id()));
        assert_ne!(second.id(), first_id);
        let fresh = store(&c, &second, get("step")).await;
        assert!(fresh.entries.is_empty(), "{fresh:?}");
        assert_eq!(fresh.client, Some(second.id()));
        assert_eq!(fresh.revision, 0, "a store never written");
        let listed = stored_only(store(&c, &service, StoreOp::List).await);
        assert_eq!(listed.client, Some(second.id()));
        assert!(listed.entries.is_empty(), "{listed:?}");
        c.stop().await;
    })
    .await;
}

#[tokio::test]
async fn unclaimed_service_reads_an_empty_store_and_may_not_write() {
    with_deadline(async {
        let c = Cluster::start(Transport::Tcp).await;
        let service = c.publish(11, 9000).await;
        let empty = Stored {
            client: None,
            revision: 0,
            applied: true,
            entries: vec![],
        };
        assert_eq!(store(&c, &service, get("step")).await, empty);
        assert_eq!(stored_only(store(&c, &service, StoreOp::List).await), empty);
        for op in [put("step", "5"), delete("step")] {
            let kind = op.kind();
            let err = ops::store(&service.bound(), op, c.net()).await.unwrap_err();
            assert!(
                matches!(&err, Error::Rejected(reason)
                    if *reason == format!("service {} is not claimed", service.id())),
                "{kind}: {err}"
            );
        }
        c.stop().await;
    })
    .await;
}

#[tokio::test]
async fn mesh_data_says_where_a_claims_parties_listen() {
    for &t in TRANSPORTS {
        with_deadline(async {
            let c = Cluster::start(t).await;
            let service = c.publish(12, 9000).await;
            // Before any claim: the service's side only, from an "empty"
            // store that nobody owns.
            let alone = store(&c, &service, get("nsm_mesh_data")).await;
            assert_eq!((alone.client, alone.revision), (None, 0), "{t:?}");
            assert_eq!(alone.entries.len(), 1, "{t:?}: {alone:?}");
            assert_eq!(alone.entries[0].version, 0, "{t:?}");
            let data = alone.mesh_data().unwrap().expect("mesh data");
            assert_eq!(data.nsm_key, Key::from(12), "{t:?}");
            assert_eq!(data.nsm_service_id, Some(service.id()), "{t:?}");
            assert_eq!(data.nsm_mesh_service, Some(service.bound()), "{t:?}");
            assert_eq!(data.nsm_mesh_service_port, Some(service.bound().port));
            assert_eq!(data.nsm_service_port, Some(9000), "{t:?}");
            assert_eq!(data.nsm_service_address.as_deref(), Some("127.0.0.1"));
            assert_eq!(data.nsm_client_id, None, "{t:?}");
            assert_eq!(data.nsm_mesh_client, None, "{t:?}");
            // The client's keys are not set yet, the service's are, each
            // with the field's text.
            let missing = store(&c, &service, get("nsm_mesh_client")).await;
            assert!(missing.entries.is_empty(), "{t:?}: {missing:?}");
            let port = store(&c, &service, get("nsm_service_port")).await;
            assert_eq!(
                port.entries
                    .iter()
                    .map(|e| (e.value.as_str(), e.version))
                    .collect::<Vec<_>>(),
                [("9000", 0)],
                "{t:?}"
            );

            // Paired: the same answer through either party, naming both.
            let client = c.claim(12).await;
            let via_client = store(&c, &client, get("nsm_mesh_data")).await;
            let via_service = store(&c, &service, get("nsm_mesh_data")).await;
            assert_eq!(via_client, via_service, "{t:?}");
            assert_eq!(via_client.client, Some(client.id()), "{t:?}");
            let data = via_client.mesh_data().unwrap().expect("mesh data");
            assert_eq!(data.nsm_client_id, Some(client.id()), "{t:?}");
            assert_eq!(data.nsm_mesh_client, Some(client.bound()), "{t:?}");
            assert_eq!(data.nsm_mesh_service, Some(service.bound()), "{t:?}");
            // The combined service endpoint is what the claim was told.
            assert_eq!(
                data.nsm_service.map(|a| a.to_string()),
                Some(client.service().expect("paired").to_string()),
                "{t:?}"
            );

            // A list shows every one of the broker's entries, at version 0,
            // beside no stored entry at all; a put of one is refused, and
            // the store is as it was.
            let listed = store(&c, &client, StoreOp::List).await;
            assert!(
                stored_only(listed.clone()).entries.is_empty(),
                "{t:?}: {listed:?}"
            );
            assert_eq!(
                listed.entries,
                via_client
                    .mesh_data()
                    .unwrap()
                    .expect("mesh data")
                    .entries()
                    .unwrap(),
                "{t:?}"
            );
            let found = store(&c, &client, get("nsm_mesh_client")).await;
            assert_eq!(found.entries[0].value, client.bound().to_string(), "{t:?}");
            let err = ops::store(&client.bound(), put("nsm_mesh_data", "mine"), c.net())
                .await
                .unwrap_err();
            assert!(
                matches!(&err, Error::Rejected(reason) if reason.contains("reserved")),
                "{t:?}: {err}"
            );
            let again = store(&c, &service, get("nsm_mesh_data")).await;
            assert_eq!(again.revision, 0, "{t:?}");
            assert_eq!(again.mesh_data().unwrap(), via_client.mesh_data().unwrap());
            c.stop().await;
        })
        .await;
    }
}

#[tokio::test]
async fn store_by_key_reaches_the_claim_without_a_party_address() {
    for &t in TRANSPORTS {
        with_deadline(async {
            let c = Cluster::start(t).await;
            let broker = c.broker_addr();
            let by_key = |party: Option<PartyId>, op: StoreOp| {
                let broker = broker.clone();
                let net = c.net();
                async move { ops::store_by_key(&broker, &Key::from(21), party, op, net).await }
            };
            // Nothing under the key.
            let err = by_key(None, StoreOp::List).await.unwrap_err();
            assert!(
                matches!(&err, Error::Rejected(r) if r == "no party under key 21"),
                "{t:?}: {err}"
            );
            // One service, nobody holding it: an empty store, no writes.
            let service = c.publish(21, 9000).await;
            let empty = by_key(None, StoreOp::List).await.unwrap();
            assert_eq!((empty.client, empty.revision), (None, 0), "{t:?}");
            let err = by_key(None, put("step", "5")).await.unwrap_err();
            assert!(
                matches!(&err, Error::Rejected(r) if r.contains("not claimed")),
                "{t:?}: {err}"
            );
            // One claim: the key alone, or either party by id, is that store,
            // the same one the parties relay to.
            let client = c.claim(21).await;
            let written = by_key(None, put("step", "5")).await.unwrap();
            assert_eq!(written.client, Some(client.id()), "{t:?}");
            for party in [None, Some(client.id()), Some(service.id())] {
                let read = by_key(party, get("step")).await.unwrap();
                assert_eq!(read, written, "{t:?} {party:?}");
            }
            assert_eq!(store(&c, &service, get("step")).await, written, "{t:?}");
            // The target enum is the front-ends' way in, and the mesh data
            // resolves the same way.
            let target = ops::StoreTarget::Key {
                broker: broker.clone(),
                key: Key::from(21),
                party: None,
            };
            let mesh = target
                .store(get("nsm_mesh_data"), c.net())
                .await
                .unwrap()
                .mesh_data()
                .unwrap()
                .expect("mesh data");
            assert_eq!(mesh.nsm_mesh_client, Some(client.bound()), "{t:?}");
            assert_eq!(mesh.nsm_mesh_service, Some(service.bound()), "{t:?}");
            // A spare service beside the claim changes nothing; a second
            // client makes the key ambiguous until a party is named.
            let spare = c.publish(21, 9001).await;
            assert_eq!(by_key(None, get("step")).await.unwrap(), written, "{t:?}");
            let second = c.claim(21).await;
            let err = by_key(None, get("step")).await.unwrap_err();
            let expected = format!(
                "key 21 has 2 clients ({}, {}); name one with party_id",
                client.id(),
                second.id()
            );
            assert!(
                matches!(&err, Error::Rejected(r) if *r == expected),
                "{t:?}: {err}"
            );
            let own = by_key(Some(second.id()), get("step")).await.unwrap();
            assert_eq!(
                (own.client, own.entries.len()),
                (Some(second.id()), 0),
                "{t:?}"
            );
            assert_eq!(
                by_key(Some(spare.id()), get("step")).await.unwrap(),
                own,
                "{t:?}: the second claim through its service"
            );
            // A party under another key is not under this one.
            let err = ops::store_by_key(
                &broker,
                &Key::from(22),
                Some(client.id()),
                get("step"),
                c.net(),
            )
            .await
            .unwrap_err();
            let expected = format!("no party {} under key 22", client.id());
            assert!(
                matches!(&err, Error::Rejected(r) if *r == expected),
                "{t:?}: {err}"
            );
            // The parties do not answer it: the broker does.
            let reply = c
                .raw_client()
                .call(
                    &client.bound(),
                    Message::StoreByKey {
                        rendezvous: Key::from(21),
                        party_id: None,
                        op: StoreOp::List,
                    },
                )
                .await
                .unwrap();
            assert!(
                matches!(
                    &reply,
                    Message::Nack { reason } if reason.contains("unexpected store_by_key")
                ),
                "{t:?}: {reply:?}"
            );
            c.stop().await;
        })
        .await;
    }
}

#[tokio::test]
async fn mesh_data_follows_a_repairing() {
    with_deadline(async {
        let c = Cluster::start(Transport::Tcp).await;
        let s1 = c.publish(13, 9001).await;
        let s2 = c.publish(13, 9002).await;
        let client = c.claim(13).await;
        let mut pairings = client.pairings();
        pairings.borrow_and_update();
        let before = store(&c, &client, get("nsm_mesh_data"))
            .await
            .mesh_data()
            .unwrap()
            .expect("mesh data");
        assert_eq!(before.nsm_service_id, Some(s1.id()));
        // The spare is unclaimed: its own data names no client.
        let spare = store(&c, &s2, get("nsm_mesh_data")).await;
        assert_eq!(spare.client, None);
        let spare = spare.mesh_data().unwrap().expect("mesh data");
        assert_eq!(
            (spare.nsm_service_id, spare.nsm_client_id),
            (Some(s2.id()), None)
        );

        // The first service dies and the client moves to the spare: the
        // data follows, through either party.
        c.kill(s1).await;
        while pairings.borrow_and_update().as_ref().map(|h| h.id) != Some(s2.id()) {
            pairings.changed().await.unwrap();
        }
        let after = store(&c, &client, get("nsm_mesh_data"))
            .await
            .mesh_data()
            .unwrap()
            .expect("mesh data");
        assert_eq!(after.nsm_service_id, Some(s2.id()));
        assert_eq!(after.nsm_mesh_service, Some(s2.bound()));
        assert_eq!(after.nsm_service_port, Some(9002));
        assert_eq!(after.nsm_mesh_client, before.nsm_mesh_client);
        assert_eq!(after.nsm_client_id, Some(client.id()));
        assert_eq!(
            store(&c, &s2, get("nsm_mesh_data"))
                .await
                .mesh_data()
                .unwrap(),
            Some(after)
        );
        c.stop().await;
    })
    .await;
}

#[tokio::test]
async fn store_works_in_ping_mode() {
    with_deadline(async {
        let c = Cluster::start(Transport::Http).await;
        let service = c.publish_ping(8, 9000).await;
        let client = c.claim_ping(8).await;
        let service_run = c.spawn_run(&service);
        let client_run = c.spawn_run(&client);

        let written = store(&c, &client, put("step", "5")).await;
        assert_eq!(written.client, Some(client.id()));
        assert_eq!(store(&c, &service, get("step")).await, written);
        store(&c, &service, put("done", "yes")).await;
        let listed = stored_only(store(&c, &client, StoreOp::List).await);
        assert_eq!(
            listed.keys().map(|k| k.as_str()).collect::<Vec<_>>(),
            ["done", "step"]
        );
        // The pings keep both parties registered past the staleness
        // window, and the store still answers. (That a relay alone is no
        // sign of life is pinned in the broker handler's tests.)
        tokio::time::sleep(c.timing().ping_staleness * 2).await;
        assert_eq!(c.broker().snapshot().len(), 2);
        assert_eq!(
            stored_only(store(&c, &service, StoreOp::List).await),
            listed
        );
        c.stop().await;
        service_run.abort();
        client_run.abort();
    })
    .await;
}

#[tokio::test]
async fn store_relay_requires_the_registration_token() {
    with_deadline(async {
        let c = Cluster::start(Transport::Tcp).await;
        let raw = c.raw_client();
        let broker = c.broker_addr();
        let service = c.publish(1, 9001).await;
        let client = c.claim(1).await;
        let relay = |from, token, op| Message::StoreRelay { from, token, op };
        let refused = Message::nack("unknown party or wrong token");

        // Wrong token and unknown id: the same refusal.
        let wrong = raw
            .call(&broker, relay(client.id(), wrong_token(), put("k", "v")))
            .await
            .unwrap();
        let unknown = raw
            .call(&broker, relay(PartyId(999), wrong_token(), StoreOp::List))
            .await
            .unwrap();
        assert_eq!(wrong, refused);
        assert_eq!(unknown, refused);
        // Another party's token does not work either.
        let borrowed = raw
            .call(&broker, relay(service.id(), client.token(), StoreOp::List))
            .await
            .unwrap();
        assert_eq!(borrowed, refused);
        // `store` carries no credentials, so the broker does not take it.
        let bare = raw
            .call(&broker, Message::Store { op: StoreOp::List })
            .await
            .unwrap();
        assert_eq!(bare, Message::nack("unexpected store at the broker"));
        // Nothing was written by any of that.
        let listed = stored_only(store(&c, &client, StoreOp::List).await);
        assert!(listed.entries.is_empty(), "{listed:?}");

        // With its own token each party reaches the store.
        for (from, token) in [
            (client.id(), client.token()),
            (service.id(), service.token()),
        ] {
            match raw
                .call(&broker, relay(from, token, StoreOp::List))
                .await
                .unwrap()
            {
                Message::Stored(stored) => assert_eq!(stored.client, Some(client.id()), "{from}"),
                other => panic!("{from}: {other:?}"),
            }
        }

        // A removed service's id and token no longer verify.
        let doomed = c.publish(2, 9002).await;
        let (doomed_id, doomed_token) = (doomed.id(), doomed.token());
        c.kill(doomed).await;
        c.wait_until(|snap| !snap.iter().any(|p| p.id == doomed_id))
            .await;
        let reply = raw
            .call(&broker, relay(doomed_id, doomed_token, StoreOp::List))
            .await
            .unwrap();
        assert_eq!(reply, refused);
        c.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writes_from_both_sides_are_serialised() {
    const PER_SIDE: usize = 20;
    with_deadline(async {
        let c = Cluster::start(Transport::Tcp).await;
        let service = c.publish(4, 9000).await;
        let client = c.claim(4).await;
        let mut writers = Vec::with_capacity(2 * PER_SIDE);
        for i in 0..PER_SIDE {
            for (side, party) in [("client", &client), ("service", &service)] {
                let addr = party.bound();
                let net = c.net().clone();
                let value = format!("{side}-{i}");
                writers.push(tokio::spawn(async move {
                    let reply = ops::store(&addr, put("shared", &value), &net).await;
                    (value, reply)
                }));
            }
        }
        let mut versions = Vec::with_capacity(writers.len());
        for writer in writers {
            let (value, reply) = writer.await.unwrap();
            let stored = reply.unwrap_or_else(|e| panic!("{value}: {e}"));
            let (written, version) = value_of(&stored, "shared").expect("the entry as written");
            assert_eq!(written, value);
            versions.push((version, value));
        }
        versions.sort();
        versions.dedup_by_key(|(version, _)| *version);
        assert_eq!(
            versions.len(),
            2 * PER_SIDE,
            "every write has its own version"
        );

        // The last write in the broker's order is the one that stayed.
        let (highest, last_value) = versions.last().cloned().unwrap();
        let read = store(&c, &client, get("shared")).await;
        assert_eq!(value_of(&read, "shared"), Some((last_value, highest)));
        assert_eq!(read.revision, highest);
        c.stop().await;
    })
    .await;
}

/// A put that applies only if `key` is at `if_version` (0: not set).
fn put_if(key: &str, value: &str, if_version: u64) -> StoreOp {
    StoreOp::Put {
        key: store_key(key),
        value: value.into(),
        if_version: Some(if_version),
    }
}

/// Add one to the counter under `key` through the party at `addr`, the way a
/// job script would: read the value and its version, write the value plus
/// one if the version is still the same, and start over when it is not.
/// Returns how many attempts missed.
async fn increment(addr: &nsm::net::Addr, key: &str, net: &ops::NetOpts, who: &str) -> usize {
    for missed in 0..1000 {
        let read = ops::store(addr, get(key), net)
            .await
            .unwrap_or_else(|e| panic!("{who}: get: {e}"));
        let (count, version) = match value_of(&read, key) {
            Some((value, version)) => {
                let count: u64 = value
                    .parse()
                    .unwrap_or_else(|e| panic!("{who}: {value:?}: {e}"));
                (count, version)
            }
            None => (0, 0),
        };
        let next = (count + 1).to_string();
        let written = ops::store(addr, put_if(key, &next, version), net)
            .await
            .unwrap_or_else(|e| panic!("{who}: put: {e}"));
        if written.applied {
            assert_eq!(
                value_of(&written, key).map(|(value, _)| value),
                Some(next),
                "{who}"
            );
            return missed;
        }
        // Missed: nothing changed, and the reply says where the key is now,
        // which is never where this attempt expected it.
        assert_ne!(
            value_of(&written, key).map_or(0, |(_, v)| v),
            version,
            "{who}: a missed condition names another version"
        );
    }
    panic!("{who}: 1000 attempts in a row missed")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compare_and_set_increments_from_both_sides_lose_no_update() {
    const PER_SIDE: usize = 20;
    for t in [Transport::Tcp, Transport::Http] {
        with_deadline(async {
            let c = Cluster::start(t).await;
            let service = c.publish(4, 9000).await;
            let client = c.claim(4).await;
            let mut sides = Vec::new();
            for (side, party) in [("client", &client), ("service", &service)] {
                let addr = party.bound();
                let net = c.net().clone();
                sides.push(tokio::spawn(async move {
                    let mut missed = 0;
                    for i in 0..PER_SIDE {
                        let who = format!("{t:?} {side} increment {i}");
                        missed += increment(&addr, "counter", &net, &who).await;
                    }
                    missed
                }));
            }
            let mut missed = 0;
            for side in sides {
                missed += side.await.unwrap();
            }
            let read = store(&c, &client, get("counter")).await;
            let (value, _) = value_of(&read, "counter").expect("the counter is set");
            assert_eq!(
                value,
                (2 * PER_SIDE).to_string(),
                "{t:?}: every increment counted ({missed} attempts missed and were retried)"
            );
            c.stop().await;
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_create_only_puts_have_exactly_one_winner() {
    const ROUNDS: usize = 10;
    const PER_SIDE: usize = 3;
    with_deadline(async {
        let c = Cluster::start(Transport::Tcp).await;
        let service = c.publish(4, 9000).await;
        let client = c.claim(4).await;
        for round in 0..ROUNDS {
            let key = format!("task-{round}");
            let mut claims = Vec::new();
            for i in 0..PER_SIDE {
                for (side, party) in [("client", &client), ("service", &service)] {
                    let addr = party.bound();
                    let net = c.net().clone();
                    let (key, value) = (key.clone(), format!("{side}-{i}"));
                    claims.push(tokio::spawn(async move {
                        let reply = ops::store(&addr, put_if(&key, &value, 0), &net).await;
                        (value, reply)
                    }));
                }
            }
            let mut winners = Vec::new();
            let mut losers = Vec::new();
            for claim in claims {
                let (value, reply) = claim.await.unwrap();
                let reply = reply.unwrap_or_else(|e| panic!("round {round}: {value}: {e}"));
                if reply.applied {
                    winners.push((value, reply));
                } else {
                    losers.push((value, reply));
                }
            }
            assert_eq!(winners.len(), 1, "round {round}: exactly one create wins");
            let (won, winning) = &winners[0];
            let entry = value_of(winning, &key).expect("the entry as written");
            assert_eq!(&entry.0, won, "round {round}");
            // Every loser was told who won, and nothing it sent was written.
            assert_eq!(losers.len(), 2 * PER_SIDE - 1, "round {round}");
            for (value, reply) in &losers {
                assert_eq!(
                    value_of(reply, &key).as_ref(),
                    Some(&entry),
                    "round {round}: {value} sees the winner's entry"
                );
            }
            let read = store(&c, &service, get(&key)).await;
            assert_eq!(value_of(&read, &key), Some(entry), "round {round}");
        }
        c.stop().await;
    })
    .await;
}

#[tokio::test]
async fn a_full_store_refuses_a_write_and_keeps_its_contents() {
    for &t in TRANSPORTS {
        with_deadline(async {
            let c = Cluster::start(t).await;
            let service = c.publish(7, 9000).await;
            let client = c.claim(7).await;
            // Two values of 10 KiB each do not fit the default 16 KiB budget.
            let first = "a".repeat(10 * 1024);
            let written = store(&c, &client, put("first", &first)).await;
            let err = ops::store(
                &service.bound(),
                put("second", &"b".repeat(10 * 1024)),
                c.net(),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(&err, Error::Rejected(reason) if reason.starts_with("store full: ")),
                "{t:?}: {err}"
            );
            let listed = stored_only(store(&c, &service, StoreOp::List).await);
            assert_eq!(listed.entries, written.entries, "{t:?}");
            assert_eq!(listed.revision, written.revision, "{t:?}");
            // A smaller value in the same entry always fits.
            store(&c, &service, put("first", "short")).await;
            store(&c, &client, put("second", "fits now")).await;
            c.stop().await;
        })
        .await;
    }
}

#[tokio::test]
async fn a_write_acknowledged_before_a_send_is_visible_once_the_text_arrives() {
    with_deadline(async {
        let c = Cluster::start(Transport::Tcp).await;
        let service = c.publish(9, 9000).await;
        let client = c.claim(9).await;
        for (writer, reader, text) in [(&client, &service, "go"), (&service, &client, "done")] {
            let written = store(&c, writer, put(text, "payload")).await;
            ops::send(&writer.bound(), text.into(), c.net())
                .await
                .unwrap();
            // The reader learns about the text the way an operator does, by
            // polling collect; by then the write is there.
            loop {
                let collected = ops::collect(&reader.bound(), c.net()).await.unwrap();
                if collected.text().as_deref() == Some(text) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let read = store(&c, reader, get(text)).await;
            assert_eq!(read.entries, written.entries, "{text}");
        }
        c.stop().await;
    })
    .await;
}

#[tokio::test]
async fn text_keys_pair_and_are_shown_as_text() {
    let key: Key = "job-17/step.2:a".parse().unwrap();
    for &t in TRANSPORTS {
        with_deadline(async {
            let c = Cluster::start(t).await;
            let service = c.publish(key.clone(), 9000).await;
            let client = c.claim(key.clone()).await;
            assert_eq!(client.service().expect("paired").id, service.id(), "{t:?}");
            // Another spelling is another key.
            let other: Key = "JOB-17/step.2:a".parse().unwrap();
            let err = c.try_claim(other.clone()).await.unwrap_err();
            assert!(
                err.to_string()
                    .contains(&format!("no service available for key {other}")),
                "{t:?}: {err}"
            );
            // The broker reports the key as text: in the mesh data reached
            // by key, and in its snapshot.
            let data =
                ops::store_by_key(&c.broker_addr(), &key, None, get("nsm_mesh_data"), c.net())
                    .await
                    .unwrap();
            let mesh = data.mesh_data().unwrap().expect("mesh data");
            assert_eq!(mesh.nsm_key, key, "{t:?}");
            let snapshot = c.broker().snapshot();
            assert_eq!(snapshot.len(), 2, "{t:?}");
            assert!(snapshot.iter().all(|p| p.key == key), "{t:?}: {snapshot:?}");
            c.stop().await;
        })
        .await;
    }
}
