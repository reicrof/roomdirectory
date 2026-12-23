use super::*;
use crate::wire::{PathSample, Player};

fn setup(limit: usize) -> Directory {
    let dir = test_directory(limit);
    dir.borrow_mut().enable_monitor().unwrap();
    dir.borrow_mut().random_codes = false;
    dir
}

fn start(dir: &Directory, who: u8) -> Result<Registration> {
    Registry::register(
        dir,
        7,
        Ipv4Addr::new(192, 0, 2, who),
        [who; 32],
        [who + 32; 32],
    )
}

fn quit(mut host: Registration) {
    host.quit();
}

#[test]
fn eight_is_a_cap_not_a_reservation() {
    let dir = setup(8);
    let initial = dir.borrow().snapshot();
    assert_eq!(initial["rooms"], serde_json::json!([]));
    assert_eq!(initial["hosting"]["limit"], 8);
    let mut hosts: Vec<_> = (1..=8).map(|i| start(&dir, i).unwrap()).collect();
    assert_eq!(hosts[7].code, "IMN7");
    assert!(matches!(start(&dir, 9), Err(Error::Busy)));
    let fourth = hosts.remove(3);
    let old = fourth.id;
    quit(fourth);
    let new = start(&dir, 9).unwrap();
    assert!(new.id > old);
    assert_eq!(new.code, "IMN3");
    let mut reg = dir.borrow_mut();
    let s = reg.snapshot();
    let instance = s["instance"].as_str().unwrap();
    let revision = s["revision"].as_u64().unwrap();
    assert!(!reg.terminate(instance, revision, old));
    assert!(!reg.set_paused(instance, revision, Some(old), true));
    assert_eq!(reg.rooms.len(), 8);
    drop(reg);
    quit(new);
    for host in hosts {
        quit(host);
    }
    assert!(dir.borrow().rooms.is_empty());
}

#[test]
fn reconnect_preserves_identity_and_capacity_but_invalidates_old_offers() {
    let dir = setup(1);
    let host = start(&dir, 1).unwrap();
    let id = host.id;
    let first = Registry::route(&dir, 7, &host.code, 2).unwrap();
    assert!(matches!(start(&dir, 1), Err(Error::Denied)));
    drop(host);
    assert!(matches!(start(&dir, 2), Err(Error::Busy)));
    assert!(matches!(
        Registry::route(&dir, 7, "IMN0", 2),
        Err(Error::NotFound)
    ));
    let state = dir.borrow().snapshot();
    assert_eq!(state["hosting"]["reserved"], 1);
    assert_eq!(state["hosting"]["active"], 0);
    assert!(dir.borrow_mut().set_paused(
        state["instance"].as_str().unwrap(),
        state["revision"].as_u64().unwrap(),
        Some(id),
        true
    ));
    let ip = Ipv4Addr::LOCALHOST;
    assert!(matches!(
        Registry::register(&dir, 7, ip, [4; 32], [33; 32]),
        Err(Error::Denied)
    ));
    assert!(matches!(
        Registry::register(&dir, 8, ip, [1; 32], [33; 32]),
        Err(Error::Denied)
    ));
    dir.borrow_mut().hosting = false;
    let back = Registry::register(&dir, 7, ip, [1; 32], [33; 32]).unwrap();
    assert_eq!(back.id, id);
    assert!(matches!(
        Registry::route(&dir, 7, "IMN0", 2),
        Err(Error::Locked)
    ));
    assert_eq!(back.code, "IMN0");
    let resumed = dir.borrow().snapshot();
    assert!(dir.borrow_mut().set_paused(
        resumed["instance"].as_str().unwrap(),
        resumed["revision"].as_u64().unwrap(),
        Some(id),
        false
    ));
    assert!(matches!(
        first.check_current(&dir.borrow()),
        Err(Error::NotFound)
    ));
    assert!(Registry::route(&dir, 7, "IMN0", 2).is_ok());
    assert_eq!(dir.borrow().snapshot()["totals"]["created"], 1);
    quit(back);
    assert!(matches!(start(&dir, 2), Err(Error::HostingDisabled)));
}

#[test]
fn held_room_expires_at_thirty_seconds() {
    let dir = setup(1);
    let now = Instant::now();
    drop(start(&dir, 1).unwrap());
    let mut reg = dir.borrow_mut();
    let Connection::Reconnecting { until } = reg.rooms[&1].connection else {
        panic!()
    };
    assert!(until >= now + Duration::from_secs(30));
    assert!(until <= Instant::now() + Duration::from_secs(30));
    reg.expire_rooms(until - Duration::from_nanos(1));
    assert_eq!(reg.rooms.len(), 1);
    reg.expire_rooms(until);
    assert!(reg.rooms.is_empty());
    drop(reg);
    assert_eq!(start(&dir, 2).unwrap().code, "IMN0");
}

#[test]
fn per_ip_limit_and_rate_limit_apply_to_all_hosts() {
    let dir = setup(8);
    let at = |i| Registry::register(&dir, 7, Ipv4Addr::LOCALHOST, [i; 32], [i + 32; 32]);
    let one = at(1).unwrap();
    let two = at(2).unwrap();
    drop(one);
    dir.borrow_mut().hosting = false;
    assert!(matches!(at(3), Err(Error::HostingDisabled)));
    dir.borrow_mut().hosting = true;
    dir.borrow_mut().paused = true;
    assert!(matches!(at(3), Err(Error::Locked)));
    dir.borrow_mut().paused = false;
    assert!(matches!(at(3), Err(Error::Busy)));
    quit(two);
    quit(at(3).unwrap());
    quit(at(4).unwrap());
    assert!(matches!(at(5), Err(Error::Busy)));
    quit(at(1).unwrap());
}

#[test]
fn no_stale_heartbeat_or_cleanup_after_force_close() {
    let dir = setup(1);
    let mut host = start(&dir, 1).unwrap();
    let state = dir.borrow().snapshot();
    let instance = state["instance"].as_str().unwrap();
    assert!(dir.borrow_mut().terminate(instance, 1, host.id));
    assert_eq!(*host.end.borrow(), Some(Error::Terminated));
    assert!(matches!(start(&dir, 1), Err(Error::Terminated)));
    let replacement = start(&dir, 2).unwrap();
    host.quit();
    assert_eq!(host.heartbeat(Duration::ZERO, None), Err(Error::Expired));
    assert_eq!(host.players(vec![]), Err(Error::Expired));
    drop(host);
    assert!(dir.borrow().rooms.contains_key(&replacement.id));
    assert!(Registry::route(&dir, 7, &replacement.code, 2).is_ok());
}

#[test]
fn lowering_cap_cannot_evict_or_partially_apply_changes() {
    let dir = setup(8);
    let _one = start(&dir, 1).unwrap();
    drop(start(&dir, 2).unwrap());
    let mut reg = dir.borrow_mut();
    let initial = reg.snapshot();
    for args in [(0, 64, 5), (1, 64, 5), (17, 64, 5), (8, 0, 5), (8, 64, 1)] {
        assert!(!reg.set_limits(args.0, args.1, args.2));
        assert_eq!(reg.snapshot()["limits"], initial["limits"]);
    }
    assert!(reg.set_limits(2, 64, 20));
    assert_eq!(reg.room_limit, 2);
    assert_eq!(reg.idle_s, 20);
    assert_eq!(reg.relay.limit_kib_s(), 64);
}

#[test]
fn paths_and_players_follow_the_current_heartbeat() {
    let dir = setup(4);
    let host = start(&dir, 1).unwrap();
    let report = [
        None,
        Some(PathSample {
            active: 1,
            joins: 2,
        }),
        None,
    ];
    let player = Player {
        peer: 1,
        path: 1,
        ping_tenths: Some(137),
    };
    assert_eq!(host.players(vec![player]), Err(Error::Malformed));
    host.heartbeat(Duration::from_millis(3), Some(report))
        .unwrap();
    assert_eq!(host.players(vec![]), Err(Error::Malformed));
    host.players(vec![player]).unwrap();
    assert_eq!(host.players(vec![player]), Err(Error::Malformed));
    let s = dir.borrow().snapshot();
    assert_eq!(s["rooms"][0]["players"][0]["ping_ms"], 13.7);
    assert_eq!(s["paths"]["punch"]["joins"], 2);
    assert!(!s.to_string().contains("192.0.2."));
    host.heartbeat(Duration::ZERO, Some(report)).unwrap();
    assert!(dir.borrow().snapshot()["rooms"][0]["players"].is_null());
    assert_eq!(dir.borrow().snapshot()["paths"]["punch"]["joins"], 2);
    assert_eq!(host.heartbeat(Duration::ZERO, None), Err(Error::Malformed));
    assert!(dir.borrow().rooms[&host.id].empty_since.is_none());
}

#[test]
fn expiry_does_not_require_admin_or_active_clients() {
    let dir = test_directory(2);
    let one = start(&dir, 1).unwrap();
    let two = start(&dir, 2).unwrap();
    let active = [
        None,
        None,
        Some(PathSample {
            active: 1,
            joins: 1,
        }),
    ];
    two.heartbeat(Duration::ZERO, Some(active)).unwrap();
    dir.borrow_mut()
        .expire_rooms(Instant::now() + Duration::from_secs(600));
    assert_eq!(*one.end.borrow(), Some(Error::Idle));
    assert_eq!(*two.end.borrow(), None);
    dir.borrow_mut().expire_rooms(Instant::now() + MAX_AGE);
    assert_eq!(*two.end.borrow(), Some(Error::HostExpired));
    assert!(dir.borrow().rooms.is_empty());
}

#[tokio::test]
async fn an_offer_in_flight_cannot_complete_after_code_reuse() {
    let dir = setup(1);
    let mut host = start(&dir, 1).unwrap();
    let route = Registry::route(&dir, 7, "IMN0", 3).unwrap();
    let issue = route.admit(Ipv4Addr::LOCALHOST.into());
    let change = async {
        let offer = host.offers.recv().await.unwrap();
        quit(host);
        let replacement = start(&dir, 2).unwrap();
        assert_eq!(replacement.code, "IMN0");
        offer.reply.send(Ok(())).unwrap();
        replacement
    };
    let (result, _replacement) = tokio::join!(issue, change);
    assert!(matches!(result, Err(Error::NotFound)));
}

#[tokio::test]
async fn lock_survives_a_reconnect_but_never_moves_to_the_next_host() {
    let dir = setup(1);
    let host = start(&dir, 1).unwrap();
    let initial = dir.borrow().snapshot();
    let instance = initial["instance"].as_str().unwrap();
    let open = Registry::route(&dir, 7, "IMN0", 2).unwrap();
    Registry::set_password(
        &dir,
        instance,
        1,
        host.id,
        Some("sample for one match".into()),
    )
    .await
    .unwrap();
    assert!(matches!(
        open.check_current(&dir.borrow()),
        Err(Error::Locked)
    ));
    drop(host);
    let back = start(&dir, 1).unwrap();
    assert!(dir.borrow().rooms[&back.id].password.is_some());
    quit(back);
    let next = start(&dir, 2).unwrap();
    assert!(dir.borrow().rooms[&next.id].password.is_none());
    assert!(Registry::route(&dir, 7, "IMN0", 2).unwrap().authorized);
}
