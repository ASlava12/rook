use rook_store::{EventKind, Kind, NewEvent, ObjectId, SessionMeta, Store};

#[test]
fn bounded_objects_admit_raw_and_encoded_sizes_independently() {
    let (_dir, store) = tmp_store();
    for bytes in [b"small inline".to_vec(), vec![b'x'; 600_000], noise(200_000, 7)] {
        let id = store.put(Kind::Docs, &bytes).unwrap();
        let meta = store.stat_object(&id).unwrap().unwrap();
        assert_eq!(store.get_limited(&id, bytes.len(), meta.size_stored as usize).unwrap(), bytes);
        assert!(
            store
                .get_limited(&id, bytes.len() - 1, meta.size_stored as usize)
                .unwrap_err()
                .to_string()
                .contains("bounded raw/encoded")
        );
        assert!(
            store
                .get_limited(&id, bytes.len(), meta.size_stored as usize - 1)
                .unwrap_err()
                .to_string()
                .contains("bounded raw/encoded")
        );
        assert_eq!(store.get(&id).unwrap(), bytes, "ordinary reads preserve admitted objects");
    }
}

#[test]
fn bounded_reference_windows_seek_prefix_and_count_refused_rows() {
    let (_dir, store) = tmp_store();
    let id = store.put(Kind::Docs, b"owned").unwrap();
    for name in ["aaa/unrelated", "zzz/unrelated", "docs/a", "docs/b", "docs/c"] {
        store.set_ref(name, &id).unwrap();
    }
    let window = store.list_refs_limited("docs/", 2, 64).unwrap();
    assert_eq!(window.refs.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["docs/a", "docs/b"]);
    assert!(window.incomplete);
    assert!(!store.list_refs_limited("docs/", 3, 64).unwrap().incomplete);
    assert!(store.list_refs_limited("docs/", 0, 64).unwrap().incomplete);
    assert!(store.list_refs_limited("missing/", 0, 64).unwrap().refs.is_empty());
    let long = format!("docs/{}", "d".repeat(4096));
    store.set_ref(&long, &id).unwrap();
    let window = store.list_refs_limited("docs/", 4, 64).unwrap();
    assert_eq!(window.refs.len(), 3);
    assert!(window.incomplete);
}

#[test]
fn forward_ranges_exclude_oversized_metadata_outside_both_frozen_bounds() {
    let (_dir, store) = tmp_store();
    let id = rook_store::new_session_id();
    store.create_session(&SessionMeta::new(id, "frozen forward", "/owned", 0)).unwrap();
    for label in ["x".repeat(4096), "first".into(), "second".into(), "y".repeat(4096)] {
        store
            .append_event(id, NewEvent::new(EventKind::UserMessage, Kind::Message, b"owned").label(&label))
            .unwrap();
    }
    let window = store.events_range_bounded(id, 1, 3, 128, 256).unwrap();
    assert_eq!(window.iter().map(|e| e.seq).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(store.events_range_bounded(id, 1, 3, 1, 256).unwrap()[0].seq, 1);
    for (from, before, refused) in [(0, 3, 0), (1, 4, 3)] {
        let error = store.events_range_bounded(id, from, before, 128, 256).unwrap_err().to_string();
        assert!(error.contains(&format!("event #{refused}")) && error.contains("256-byte"), "{error}");
    }
    assert_eq!(store.events_bounded(id, 1, 2, 256).unwrap().len(), 2);
    assert!(store.events_bounded(id, 1, 3, 256).is_err());
    assert_eq!(store.events(id, 0, 128).unwrap().len(), 4, "legacy readers keep all metadata");
}

#[test]
fn forward_ranges_keep_empty_inverted_zero_and_exclusive_bounds_inside_one_session() {
    let (_dir, store) = tmp_store();
    let id = rook_store::new_session_id();
    store.create_session(&SessionMeta::new(id, "forward bounds", "/owned", 0)).unwrap();
    for _ in 0..4 {
        store.append_event(id, NewEvent::new(EventKind::Note, Kind::Message, b"owned")).unwrap();
    }
    let other = rook_store::new_session_id();
    store.create_session(&SessionMeta::new(other, "other session", "/owned", 0)).unwrap();
    store.append_event(other, NewEvent::new(EventKind::Note, Kind::Message, b"other")).unwrap();
    let events = store.events_range_bounded(id, 1, 3, 128, 256).unwrap();
    assert_eq!(events.iter().map(|e| (e.session, e.seq)).collect::<Vec<_>>(), [(id, 1), (id, 2)]);
    for (from, before, count) in [(0, 0, 1), (4, 2, 1), (0, 4, 0), (u64::MAX, u64::MAX, 1)] {
        assert!(store.events_range_bounded(id, from, before, count, 0).unwrap().is_empty());
    }
    assert!(store.events_range_bounded(id, 0, 1, 1, 0).is_err());
}

#[test]
fn reverse_event_metadata_is_admitted_before_an_oversized_label_is_decoded() {
    let (_dir, store) = tmp_store();
    let id = rook_store::new_session_id();
    store.create_session(&SessionMeta::new(id, "bounded reverse", "/owned", 0)).unwrap();
    for label in ["old".into(), "x".repeat(4096), "newest".into()] {
        store
            .append_event(id, NewEvent::new(EventKind::Note, Kind::Message, b"owned").label(&label))
            .unwrap();
    }
    let newest = store.events_before_bounded(id, 0, 3, 1, 256).unwrap();
    assert_eq!(newest.len(), 1);
    assert_eq!(newest[0].seq, 2, "a narrow tail need not load an older oversized record");
    let unrestricted = store.events_before(id, 3, 3).unwrap();
    assert!(unrestricted[1].record.label.len() > 256, "the fixture must exceed the byte bound");
    let error = store.events_before_bounded(id, 0, 3, 2, 256).unwrap_err().to_string();
    assert!(error.contains("event #1") && error.contains("256-byte"), "{error}");
    let admitted = store.events_before_bounded(id, 0, 3, 3, 8192).unwrap();
    assert_eq!(admitted.iter().map(|e| e.seq).collect::<Vec<_>>(), [0, 1, 2]);
    let stage = store.events_before_bounded(id, 2, 3, 128, 256).unwrap();
    assert_eq!(stage.iter().map(|e| e.seq).collect::<Vec<_>>(), [2]);
}

#[test]
fn reverse_event_metadata_windows_keep_the_exclusive_tail_and_empty_bounds() {
    let (_dir, store) = tmp_store();
    let id = rook_store::new_session_id();
    store.create_session(&SessionMeta::new(id, "frozen tail", "/owned", 0)).unwrap();
    for _ in 0..4 {
        store.append_event(id, NewEvent::new(EventKind::AssistantMessage, Kind::Message, b"owned")).unwrap();
    }
    let window = store.events_before_bounded(id, 0, 3, 2, 256).unwrap();
    assert_eq!(
        window.iter().map(|e| e.seq).collect::<Vec<_>>(),
        [1, 2],
        "late events are outside the fixed window"
    );
    assert!(store.events_before_bounded(id, 0, 0, 128, 0).unwrap().is_empty());
    assert!(store.events_before_bounded(id, 0, 3, 0, 0).unwrap().is_empty());
    assert!(store.events_before_bounded(id, 4, 3, 128, 0).unwrap().is_empty());
    assert!(
        store.events_before_bounded(id, 0, 3, 1, 0).is_err(),
        "zero metadata bytes must refuse a nonempty record"
    );
}

#[test]
fn session_metadata_admission_refuses_an_actual_oversized_saved_record() {
    let (_dir, store) = tmp_store();
    let id = rook_store::new_session_id();
    let session = SessionMeta::new(id, "x".repeat(4096), "/owned", 0);
    store.create_session(&session).unwrap();
    assert!(store.get_session(id).unwrap().unwrap().title.len() > 128);
    assert!(store.get_session_limited(id, 128).unwrap_err().to_string().contains("128"));
    assert_eq!(store.get_session_limited(id, 8192).unwrap().unwrap().title, session.title);
}

/// xorshift64*, so "incompressible" test data really is incompressible.
fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..len)
        .map(|_| {
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            x.wrapping_mul(0x2545F4914F6CDD1D) as u8
        })
        .collect()
}

fn tmp_store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    (dir, store)
}

#[test]
fn zero_prompt_claim_quota_refuses_new_keys_but_keeps_saved_retries_readable() {
    let (dir, store) = tmp_store();
    let session = rook_store::new_session_id();
    store.create_session(&SessionMeta::new(session, "quota", "/tmp", 0)).unwrap();
    let prefix = format!("chat-prompt/session/{session:032x}/");
    let first = format!("{prefix}first");
    let second = format!("{prefix}second");

    assert!(store.kv_claim_session_limited(session, &first, &prefix, b"first", 32, 0).is_err());
    assert!(store.kv_get(&first).unwrap().is_none(), "zero quota must not publish its first key");
    assert_eq!(store.kv_claim_session_limited(session, &first, &prefix, b"first", 32, 1).unwrap(), None);
    assert!(store.kv_claim_session_limited(session, &second, &prefix, b"second", 32, 1).is_err());
    assert!(store.kv_get(&second).unwrap().is_none());
    assert_eq!(
        store.kv_claim_session_limited(session, &first, &prefix, b"replacement", 32, 0).unwrap(),
        Some(b"first".to_vec()),
        "a reduced count quota must not replace or hide the saved retry receipt"
    );
    assert!(store.kv_claim_session_limited(session, &second, &prefix, b"second", 32, 0).is_err());
    drop(store);
    let reopened = Store::open(dir.path()).unwrap();
    assert_eq!(reopened.kv_get(&first).unwrap(), Some(b"first".to_vec()));
    assert!(reopened.kv_get(&second).unwrap().is_none());
}

#[test]
fn session_key_pages_are_bounded_exclusive_and_survive_deleted_cursors() {
    let (_dir, store) = tmp_store();
    for id in [0, 2, 4, 6, u128::MAX] {
        store.create_session(&SessionMeta::new(id, "page", "/tmp", 0)).unwrap();
    }
    assert!(store.list_sessions().unwrap().len() > 2);
    assert_eq!(store.session_ids_after(None, 2).unwrap(), [0, 2]);
    store.delete_session(2).unwrap();
    assert_eq!(store.session_ids_after(Some(2), 2).unwrap(), [4, 6]);
    assert_eq!(store.session_ids_after(Some(6), 2).unwrap(), [u128::MAX]);
    assert!(store.session_ids_after(Some(u128::MAX), 2).unwrap().is_empty());
    assert!(store.session_ids_after(None, 0).unwrap().is_empty());
}

#[test]
fn receipt_values_and_events_commit_together_and_failed_appends_publish_neither() {
    let (dir, store) = tmp_store();
    let session = rook_store::new_session_id();
    store.kv_set("receipt", b"queued").unwrap();
    let event = || NewEvent::new(EventKind::UserMessage, Kind::Message, b"correction");
    assert!(store.append_events_with_values(session, [event()], &[("receipt", b"accepted")]).is_err());
    assert_eq!(store.kv_get("receipt").unwrap().unwrap(), b"queued");
    assert!(store.get_session(session).unwrap().is_none());
    store.create_session(&SessionMeta::new(session, "atomic", "/tmp", rook_store::now_unix())).unwrap();
    let [seq] = store.append_events_with_values(session, [event()], &[("receipt", b"accepted")]).unwrap();
    assert_eq!(seq, 0);
    assert_eq!(store.not_on_disk_yet(), 0, "a receipt is durable at return, without a later flush");
    drop(store);
    let reopened = Store::open(dir.path()).unwrap();
    assert_eq!(reopened.kv_get("receipt").unwrap().unwrap(), b"accepted");
    let events = reopened.events(session, 0, 10).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(reopened.get(&events[0].record.body).unwrap(), b"correction");
}

#[test]
fn a_receipt_encoding_failure_rolls_back_its_event_and_sequence() {
    let (dir, store) = tmp_store();
    let session = rook_store::new_session_id();
    store.create_session(&SessionMeta::new(session, "admission", "/tmp", rook_store::now_unix())).unwrap();
    store.kv_set("admission", b"reserved").unwrap();
    let event = || NewEvent::new(EventKind::UserMessage, Kind::Message, b"first prompt").usage(11, 0);
    let result = store.append_event_with_receipt(session, event(), "admission", |seq| {
        assert_eq!(seq, 0);
        Err(rook_store::StoreError::Encoding("injected receipt failure".into()))
    });
    assert!(result.unwrap_err().to_string().contains("injected receipt failure"));
    assert!(store.events(session, 0, 10).unwrap().is_empty());
    let meta = store.get_session(session).unwrap().unwrap();
    assert_eq!((meta.next_seq, meta.event_count, meta.tokens_in), (0, 0, 0));
    assert_eq!(store.kv_get("admission").unwrap().unwrap(), b"reserved");
    let seq = store
        .append_event_with_receipt(session, event(), "admission", |seq| Ok(seq.to_le_bytes().to_vec()))
        .unwrap();
    assert_eq!(seq, 0);
    assert_eq!(store.not_on_disk_yet(), 0);
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(store.kv_get("admission").unwrap().unwrap(), 0_u64.to_le_bytes());
    assert_eq!(store.events(session, 0, 10).unwrap().len(), 1);
    assert_eq!(store.get_session(session).unwrap().unwrap().tokens_in, 11);
}

#[test]
fn generated_receipts_name_their_actual_event_under_concurrent_appends() {
    let (_dir, store) = tmp_store();
    let session = rook_store::new_session_id();
    store
        .create_session(&SessionMeta::new(session, "concurrent admission", "/tmp", rook_store::now_unix()))
        .unwrap();
    std::thread::scope(|scope| {
        for writer in 0..4 {
            let store = &store;
            scope.spawn(move || {
                for index in 0..16 {
                    let body = format!("prompt-{writer}-{index}");
                    store
                        .append_event(session, NewEvent::new(EventKind::Note, Kind::Message, b"intervening"))
                        .unwrap();
                    store
                        .append_event_with_receipt(
                            session,
                            NewEvent::new(EventKind::UserMessage, Kind::Message, body.as_bytes()),
                            &body,
                            |seq| Ok(seq.to_le_bytes().to_vec()),
                        )
                        .unwrap();
                }
            });
        }
    });
    let events = store.events(session, 0, 256).unwrap();
    assert_eq!(events.len(), 128);
    for event in events.iter().filter(|event| event.record.kind == EventKind::UserMessage) {
        let body = String::from_utf8(store.get(&event.record.body).unwrap()).unwrap();
        let bytes: [u8; 8] = store.kv_get(&body).unwrap().unwrap().try_into().unwrap();
        assert_eq!(u64::from_le_bytes(bytes), event.seq);
    }
}

#[test]
fn companion_events_stay_adjacent_under_concurrent_appends_and_fork_together() {
    let (_dir, store) = tmp_store();
    let session = rook_store::new_session_id();
    store.create_session(&SessionMeta::new(session, "pairs", "/tmp", rook_store::now_unix())).unwrap();
    std::thread::scope(|scope| {
        for writer in 0..4 {
            let store = &store;
            scope.spawn(move || {
                for n in 0..20 {
                    let body = format!("{writer}/{n}");
                    let [before, after] = store
                        .append_event_pair(
                            session,
                            NewEvent::new(EventKind::Note, Kind::Message, body.as_bytes()).label("companion"),
                            NewEvent::new(EventKind::ToolResult, Kind::ToolResult, body.as_bytes())
                                .label("tool"),
                        )
                        .unwrap();
                    assert_eq!(after, before + 1);
                }
            });
        }
    });
    let events = store.events(session, 0, 1000).unwrap();
    assert_eq!(events.len(), 160);
    let (pairs, remainder) = events.as_chunks::<2>();
    assert!(remainder.is_empty());
    for pair in pairs {
        assert_eq!(pair[0].record.kind, EventKind::Note);
        assert_eq!(pair[1].record.kind, EventKind::ToolResult);
        assert_eq!(pair[0].record.body, pair[1].record.body);
    }
    let fork = rook_store::new_session_id();
    store.fork_session(session, fork, 160, "copy").unwrap();
    assert_eq!(store.events(fork, 0, 1000).unwrap().len(), 160);
    assert_eq!(store.get_session(fork).unwrap().unwrap().next_seq, 160);
}

/// A payload that looks like what an agent actually writes: small, structured,
/// and nearly identical to its neighbours.
fn message(i: usize) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "role": "assistant",
        "model": "local/qwen3-coder-30b",
        "stop_reason": "tool_use",
        "content": [{
            "type": "tool_use",
            "name": "read_file",
            "input": { "path": format!("crates/rook-core/src/agent_{i}.rs"), "offset": i }
        }],
        "usage": { "input_tokens": 12000 + i, "output_tokens": 64 }
    }))
    .unwrap()
}

#[test]
fn roundtrip_preserves_bytes() {
    let (_d, s) = tmp_store();
    for payload in [b"".as_slice(), b"short", &vec![0xABu8; 300_000]] {
        let id = s.put(Kind::Other, payload).unwrap();
        assert_eq!(s.get(&id).unwrap(), payload, "roundtrip failed for {} bytes", payload.len());
    }
}

#[test]
fn identical_content_is_stored_once() {
    let (_d, s) = tmp_store();
    let body = message(1);
    let a = s.put(Kind::Message, &body).unwrap();
    let b = s.put(Kind::Message, &body).unwrap();
    assert_eq!(a, b, "same bytes must yield the same object id");
    assert_eq!(s.stats().unwrap().objects, 1, "duplicate content must not add an object");
}

#[test]
fn large_objects_spill_to_files_small_ones_stay_inline() {
    let (d, s) = tmp_store();
    // Incompressible, so it stays above the inline threshold after encoding.
    let big = noise(3_000_000, 0xC0FFEE);
    let big_id = s.put(Kind::FileBlob, &big).unwrap();
    let small_id = s.put(Kind::Message, &message(2)).unwrap();

    assert!(s.stat_object(&big_id).unwrap().unwrap().external, "3 MB object should be external");
    assert!(!s.stat_object(&small_id).unwrap().unwrap().external, "small object should be inline");
    assert_eq!(s.get(&big_id).unwrap(), big);
    drop(s);
    let reopened = Store::open(d.path()).unwrap();
    assert_eq!(reopened.get(&big_id).unwrap(), big);
    assert_eq!(std::fs::read_dir(d.path().join("tmp")).unwrap().count(), 0);
}

#[test]
fn incompressible_data_is_not_stored_larger_than_the_original() {
    let (_d, s) = tmp_store();
    let data = noise(100_000, 0xDEADBEEF);
    let id = s.put(Kind::FileBlob, &data).unwrap();
    let meta = s.stat_object(&id).unwrap().unwrap();
    assert!(
        meta.size_stored <= meta.size_raw,
        "stored {} > raw {}: compression must never inflate",
        meta.size_stored,
        meta.size_raw
    );
}

#[test]
fn session_log_is_append_only_and_ordered() {
    let (_d, s) = tmp_store();
    let id = rook_store::new_session_id();
    s.create_session(&SessionMeta::new(id, "test", "/tmp/ws", rook_store::now_unix())).unwrap();

    for i in 0..50 {
        let seq = s
            .append_event(
                id,
                NewEvent::new(EventKind::AssistantMessage, Kind::Message, &message(i))
                    .label("model")
                    .usage(10, 5),
            )
            .unwrap();
        assert_eq!(seq, i as u64, "sequence numbers must be dense and increasing");
    }

    let events = s.events(id, 0, usize::MAX).unwrap();
    assert_eq!(events.len(), 50);
    assert!(events.windows(2).all(|w| w[0].seq < w[1].seq), "events must come back in order");

    let meta = s.get_session(id).unwrap().unwrap();
    assert_eq!(meta.event_count, 50);
    assert_eq!(meta.tokens_in, 500);
    assert_eq!(meta.tokens_out, 250);

    // A replayed payload costs a log record, not another copy of the body.
    let before = s.stats().unwrap().objects;
    s.append_event(id, NewEvent::new(EventKind::AssistantMessage, Kind::Message, &message(0)).label("model"))
        .unwrap();
    assert_eq!(s.stats().unwrap().objects, before, "repeated body must not allocate a new object");
}

#[test]
fn refs_resolve_and_list_by_prefix() {
    let (_d, s) = tmp_store();
    let a = s.put(Kind::Skill, b"skill v1 body ...........................").unwrap();
    let b = s.put(Kind::Skill, b"skill v2 body ...........................").unwrap();
    s.set_ref("skills/pdf@1.0.0", &a).unwrap();
    s.set_ref("skills/pdf@2.0.0", &b).unwrap();
    s.set_ref("memory/head", &a).unwrap();

    assert_eq!(s.get_ref("skills/pdf@2.0.0").unwrap(), Some(b));
    assert_eq!(s.list_refs("skills/").unwrap().len(), 2);
    assert_eq!(s.list_refs("").unwrap().len(), 3);
    assert!(s.delete_ref("memory/head").unwrap());
    assert_eq!(s.get_ref("memory/head").unwrap(), None);
}

#[test]
fn short_hash_prefixes_resolve_like_git() {
    let (_d, s) = tmp_store();
    let id = s.put(Kind::Message, &message(7)).unwrap();
    assert_eq!(s.resolve_prefix(&id.short()).unwrap(), Some(id));
    assert_eq!(s.resolve_prefix(&id.to_hex()).unwrap(), Some(id));
    assert_eq!(s.resolve_prefix("ffffffffff").unwrap(), None);
}

/// A mistyped id is an answer of nothing, not a panic.
///
/// An odd number of digits decodes as one byte fewer, and that was done by
/// slicing off the last *byte* of whatever was passed in. One byte back from
/// the `é` in `café` is inside it, so a hash prefix somebody typed in their own
/// alphabet took down the process that was asked about it — in a library, on an
/// argument. Found by `clippy::string_slice`, which is on in the crates that
/// read text from outside and was off everywhere when this shipped.
#[test]
fn a_hash_prefix_that_is_not_hex_resolves_to_nothing_rather_than_panicking() {
    let (_d, s) = tmp_store();
    s.put(Kind::Message, &message(7)).unwrap();
    for typed in ["café", "п", "ffff…", "日本語", "abcdé"] {
        assert_eq!(s.resolve_prefix(typed).unwrap(), None, "{typed:?} names no object");
    }
}

#[test]
fn gc_collects_only_unreachable_objects() {
    let (_d, s) = tmp_store();
    let sid = rook_store::new_session_id();
    s.create_session(&SessionMeta::new(sid, "t", "/tmp", rook_store::now_unix())).unwrap();
    s.append_event(sid, NewEvent::new(EventKind::UserMessage, Kind::Message, &message(1))).unwrap();

    let pinned = s.put(Kind::Other, b"a payload that a ref points at .........").unwrap();
    s.set_ref("skills/keep@1.0.0", &pinned).unwrap();
    let loose = s.put(Kind::ToolResult, b"output nobody references ...............").unwrap();

    let dry = s.gc(&rook_store::GcOptions { dry_run: true, min_age_secs: 0, ..Default::default() }).unwrap();
    assert_eq!(dry.collected, 1, "exactly the unreferenced object should be doomed");
    assert!(s.has(&loose).unwrap(), "dry run must not delete");

    let report = s.gc(&rook_store::GcOptions { min_age_secs: 0, ..Default::default() }).unwrap();
    assert_eq!(report.collected, 1);
    assert!(!s.has(&loose).unwrap(), "unreachable object should be gone");
    assert!(s.has(&pinned).unwrap(), "ref-reachable object must survive");
    assert_eq!(s.events(sid, 0, 10).unwrap().len(), 1, "event bodies must survive gc");
}

#[test]
fn gc_honours_the_expander_for_container_objects() {
    let (_d, s) = tmp_store();
    let leaf = s.put(Kind::FileBlob, &vec![7u8; 2048]).unwrap();
    let manifest = s.put(Kind::Snapshot, leaf.to_hex().as_bytes()).unwrap();
    s.set_ref("snapshots/latest", &manifest).unwrap();

    assert!(s.gc(&rook_store::GcOptions { dry_run: true, min_age_secs: 0, ..Default::default() }).is_err());
    assert!(s.has(&leaf).unwrap());

    let expand = |_kind: Kind, body: &[u8]| -> Vec<ObjectId> {
        std::str::from_utf8(body).ok().and_then(ObjectId::from_hex).into_iter().collect()
    };
    let report = s
        .gc(&rook_store::GcOptions { expand: Some(&expand), min_age_secs: 0, ..Default::default() })
        .unwrap();
    assert_eq!(report.collected, 0, "expander must keep the manifest's children alive");
    assert!(s.has(&leaf).unwrap());
}

#[test]
fn prune_drops_old_sessions_but_never_protected_ones() {
    let (_d, s) = tmp_store();
    let now = rook_store::now_unix();

    let mut old = SessionMeta::new(rook_store::new_session_id(), "old", "/tmp", now);
    old.updated_at = now - 400 * 86_400;
    s.create_session(&old).unwrap();

    let mut pinned = SessionMeta::new(rook_store::new_session_id(), "pinned", "/tmp", now);
    pinned.updated_at = now - 400 * 86_400;
    pinned.tags = vec!["keep".into()];
    s.create_session(&pinned).unwrap();

    let fresh = SessionMeta::new(rook_store::new_session_id(), "fresh", "/tmp", now);
    s.create_session(&fresh).unwrap();

    let policy = rook_store::RetentionPolicy {
        max_session_age_days: Some(90),
        max_sessions: None,
        max_total_bytes: None,
        max_history_entries: None,
        protect_tags: vec!["keep".into()],
    };
    let report = s.prune(&policy, false).unwrap();
    assert_eq!(report.sessions_deleted, 1);
    assert_eq!(report.protected, 1);
    assert!(s.get_session(old.id).unwrap().is_none());
    assert!(s.get_session(pinned.id).unwrap().is_some());
    assert!(s.get_session(fresh.id).unwrap().is_some());
}

/// The central compactness claim: for many small, same-shaped payloads a trained
/// dictionary beats per-object zstd by a wide margin.
#[test]
fn trained_dictionaries_beat_standalone_compression() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();

    let corpus: Vec<Vec<u8>> = (0..400).map(message).collect();
    let raw_total: usize = corpus.iter().map(|c| c.len()).sum();

    for c in &corpus {
        s.put(Kind::Message, c).unwrap();
    }
    let before = s.stats().unwrap();
    let trained = s.retrain_dictionaries(400, 16 * 1024).unwrap();
    assert!(
        trained.iter().any(|(k, _)| k == "message"),
        "a dictionary should have been trained for the message kind"
    );

    // Re-store the same corpus into a fresh store that already has the dictionary.
    let dir2 = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir2.path().join("dicts")).unwrap();
    for entry in std::fs::read_dir(dir.path().join("dicts")).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), dir2.path().join("dicts").join(entry.file_name())).unwrap();
    }
    let s2 = Store::open(dir2.path()).unwrap();
    for c in &corpus {
        s2.put(Kind::Message, c).unwrap();
    }
    let after = s2.stats().unwrap();

    assert_eq!(after.objects, before.objects);
    assert!(
        after.bytes_stored < before.bytes_stored,
        "dictionary compression ({} B) should beat standalone zstd ({} B)",
        after.bytes_stored,
        before.bytes_stored
    );
    assert!(
        after.compression_ratio() > 8.0,
        "expected >8x on same-shaped messages, got {:.1}x ({} B raw -> {} B stored)",
        after.compression_ratio(),
        raw_total,
        after.bytes_stored
    );
    // And the data must still come back intact.
    for c in &corpus {
        let id = ObjectId::of(c);
        assert_eq!(&s2.get(&id).unwrap(), c);
    }
}

#[test]
fn verify_reports_a_clean_store() {
    let (_d, s) = tmp_store();
    for i in 0..20 {
        s.put(Kind::Message, &message(i)).unwrap();
    }
    assert!(s.verify().unwrap().is_empty());
}

#[test]
fn opening_a_newer_format_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    {
        let _ = Store::open(dir.path()).unwrap();
    }
    std::fs::write(dir.path().join("format.json"), br#"{"format": 99999, "created_at": 0}"#).unwrap();
    assert!(matches!(Store::open(dir.path()), Err(rook_store::StoreError::FormatTooNew { .. })));
}

#[test]
fn session_ids_round_trip_as_ulids_in_json_and_as_integers_on_disk() {
    let id = rook_store::new_session_id();
    let mut meta = SessionMeta::new(id, "t", "/tmp", 0);
    meta.parent = Some(rook_store::new_session_id());

    let json = serde_json::to_value(&meta).unwrap();
    let text = json["id"].as_str().expect("json must carry a ULID string, not a number");
    assert_eq!(rook_store::parse_session_id(text), Some(id), "the printed id must be usable as input");
    assert!(json["parent"].is_string());
    let back: SessionMeta = serde_json::from_value(json).unwrap();
    assert_eq!(back.id, id);
    assert_eq!(back.parent, meta.parent);

    // On disk it stays a compact integer.
    let packed = postcard::to_stdvec(&meta).unwrap();
    assert!(packed.len() < 120, "postcard encoding grew to {} bytes", packed.len());
    assert_eq!(postcard::from_bytes::<SessionMeta>(&packed).unwrap().id, id);
}

#[test]
fn a_fork_keeps_exactly_the_events_before_the_split() {
    let (_d, s) = tmp_store();
    let source = rook_store::new_session_id();
    s.create_session(&SessionMeta::new(source, "src", "/tmp", rook_store::now_unix())).unwrap();
    for i in 0..5 {
        s.append_event(source, NewEvent::new(EventKind::UserMessage, Kind::Message, &message(i))).unwrap();
    }

    for split in [0u64, 1, 3, 5] {
        let fork = rook_store::new_session_id();
        let meta = s.fork_session(source, fork, split, "fork").unwrap();
        assert_eq!(meta.event_count, split, "forking at {split} kept the wrong count");
        assert_eq!(meta.next_seq, split);
        assert_eq!(s.events(fork, 0, usize::MAX).unwrap().len() as u64, split);
        assert_eq!(meta.parent, Some(source));
    }

    // The original is untouched by any of that.
    assert_eq!(s.events(source, 0, usize::MAX).unwrap().len(), 5);
}

/// Sessions of a known age, newest last.
fn aged_sessions(store: &Store, count: usize) -> Vec<u128> {
    let now = rook_store::now_unix();
    (0..count)
        .map(|i| {
            let id = rook_store::new_session_id();
            let mut meta = SessionMeta::new(id, format!("session {i}"), "/tmp", now);
            store.create_session(&meta).unwrap();
            store
                .append_event(id, NewEvent::new(EventKind::UserMessage, Kind::Message, &message(i)))
                .unwrap();
            // After the event, which stamps `updated_at` with the current time.
            meta.updated_at = now - (count - i) as i64 * 3_600;
            store.create_session(&meta).unwrap();
            id
        })
        .collect()
}

fn budget(bytes: Option<u64>) -> rook_store::RetentionPolicy {
    rook_store::RetentionPolicy {
        max_session_age_days: None,
        max_sessions: None,
        max_total_bytes: bytes,
        max_history_entries: None,
        protect_tags: vec!["keep".into()],
    }
}

#[test]
fn the_oldest_unprotected_sessions_come_back_oldest_first() {
    let (_d, s) = tmp_store();
    let sessions = aged_sessions(&s, 8);

    let picked = s.oldest_unprotected(&budget(None), 3).unwrap();
    assert_eq!(picked, sessions[..3], "oldest three, in age order");
}

#[test]
fn a_protecting_tag_keeps_a_session_out_of_the_oldest_batch() {
    let (_d, s) = tmp_store();
    let sessions = aged_sessions(&s, 4);
    let mut oldest = s.get_session(sessions[0]).unwrap().unwrap();
    oldest.tags.push("keep".into());
    s.create_session(&oldest).unwrap();

    let picked = s.oldest_unprotected(&budget(None), 2).unwrap();
    assert_eq!(picked, sessions[1..3], "the protected one is skipped, not kept");
}

#[test]
fn count_and_age_limits_delete_the_oldest_not_the_newest() {
    let (_d, s) = tmp_store();
    let sessions = aged_sessions(&s, 8);
    let policy = rook_store::RetentionPolicy { max_sessions: Some(3), ..budget(None) };

    let report = s.prune(&policy, false).unwrap();

    assert_eq!(report.sessions_deleted, 5);
    for id in &sessions[..5] {
        assert!(s.get_session(*id).unwrap().is_none(), "the oldest five go");
    }
    for id in &sessions[5..] {
        assert!(s.get_session(*id).unwrap().is_some(), "the newest three stay");
    }
}

/// One dictionary per object kind, which is the claim — and a kind below the
/// sample floor gets none rather than a bad one trained on too little.
#[test]
fn each_kind_is_trained_on_its_own_and_only_with_enough_to_learn_from() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();

    for i in 0..64 {
        s.put(Kind::Message, &message(i)).unwrap();
        s.put(Kind::FileBlob, format!("fn handler_{i}() {{ dispatch(ctx) }}\n").repeat(40).as_bytes())
            .unwrap();
    }
    for i in 0..8 {
        s.put(
            Kind::Snapshot,
            format!("{{\"root\":\"/ws\",\"files\":{{\"a{i}.rs\":\"deadbeef\"}}}}").as_bytes(),
        )
        .unwrap();
    }

    let trained: Vec<String> =
        s.retrain_dictionaries(400, 16 * 1024).unwrap().into_iter().map(|(k, _)| k).collect();

    assert!(trained.contains(&"message".to_string()), "{trained:?}");
    assert!(
        trained.contains(&"file".to_string()),
        "file blobs are the bulk of a real store and had no dictionary of their own: {trained:?}"
    );
    assert!(
        !trained.contains(&"snapshot".to_string()),
        "eight samples is not enough to learn a dictionary from: {trained:?}"
    );
}

/// An object is unreachable between being written and the event that names it
/// being appended, and a checkpoint writes every captured file before the
/// manifest holding them. The daemon runs maintenance on a timer while turns
/// are running, so a collection can land in that window — and what it would
/// take is live data whose only fault is being new.
#[test]
fn gc_leaves_alone_what_was_only_just_written() {
    let (_d, s) = tmp_store();
    let in_flight = s.put(Kind::FileBlob, b"captured, not yet named by any event .....").unwrap();

    let report = s.gc(&Default::default()).unwrap();

    assert_eq!(report.collected, 0, "nothing old enough to be certain about");
    assert_eq!(report.too_new, 1, "and it says what it held back");
    assert!(s.has(&in_flight).unwrap(), "the checkpoint can still be written");

    let swept = s.gc(&rook_store::GcOptions { min_age_secs: 0, ..Default::default() }).unwrap();
    assert_eq!(swept.collected, 1, "once the window has passed it is ordinary garbage");
}

/// A payload is written to disk *before* the transaction that records it
/// commits, and the staging file exists for the moment between the write and the
/// rename. To an index scan both look exactly like debris from a crash — so a
/// sweep that judges by the index alone deletes the payload of a `put` running
/// beside it and leaves its index entry pointing at nothing.
#[test]
fn the_orphan_sweep_spares_a_file_too_new_to_be_debris() {
    let (dir, s) = tmp_store();
    let name = "ab".repeat(32);
    let holding = dir.path().join("objects").join("ab").join("ab");
    std::fs::create_dir_all(&holding).unwrap();
    let stray = holding.join(&name);
    std::fs::write(&stray, b"a payload whose transaction has not committed yet").unwrap();

    let grace = 600;
    let age = std::fs::metadata(&stray).unwrap().modified().unwrap().elapsed().unwrap().as_secs();
    assert!(age < grace, "the file has to be inside the grace for this to test anything: {age}s");

    let spared = s.gc(&rook_store::GcOptions { min_age_secs: grace as i64, ..Default::default() }).unwrap();
    assert_eq!(spared.orphan_files_removed, 0, "a file this new is a concurrent write, not debris");
    assert!(stray.exists(), "and it is still there");

    let swept = s.gc(&rook_store::GcOptions { min_age_secs: 0, ..Default::default() }).unwrap();
    assert_eq!(swept.orphan_files_removed, 1, "one old enough is still collected");
    assert!(!stray.exists());
}

/// A model with a training cutoff guesses what "now" is, and guesses low. The
/// arithmetic is Howard Hinnant's and the interesting inputs are the boundaries
/// it was written to get right.
#[test]
fn the_date_is_the_one_the_calendar_says() {
    let on = |unix: i64| {
        // The private conversion is reached the way the caller does, through the
        // clock — so the day is pinned by choosing the second.
        rook_store::date_of_unix_for_test(unix)
    };

    assert_eq!(on(0), "1970-01-01", "the epoch");
    assert_eq!(on(86_399), "1970-01-01", "one second before it rolls over");
    assert_eq!(on(86_400), "1970-01-02");
    assert_eq!(on(951_782_400), "2000-02-29", "a leap day in a century that is a leap year");
    assert_eq!(on(1_709_164_800), "2024-02-29");
    assert_eq!(on(1_709_251_200), "2024-03-01", "the day after one");
    assert_eq!(on(4_107_542_400), "2100-03-01", "and a century that is not");
}

/// History refs are read back in the order their names sort. The name used to be
/// a millisecond stamp with the object's hash after it, so two entries written
/// inside one millisecond tied — and the tie resolved by the hash, which is to
/// say by nothing.
#[test]
fn history_keys_do_not_tie_when_the_clock_does() {
    let keys: Vec<String> = (0..500).map(|_| rook_store::history_key()).collect();

    // The precondition, stated exactly: a ULID's first ten characters are its
    // millisecond, so keys sharing them are keys the old scheme would have
    // collided on. Sliced by byte because a ULID is Crockford base32, which is
    // ASCII, so ten bytes are ten characters.
    #[allow(clippy::string_slice)]
    let same_millisecond = keys.windows(2).filter(|pair| pair[0][..10] == pair[1][..10]).count();
    assert!(same_millisecond > 0, "the keys have to outrun the clock or this proves nothing");

    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(sorted, keys, "written in order, so they must sort in order");

    let distinct: std::collections::BTreeSet<&String> = keys.iter().collect();
    assert_eq!(distinct.len(), keys.len(), "and no two may be the same name");
}

/// Reading a record, changing a field and writing it back is two transactions,
/// and an event appended between them is an event whose counters the write puts
/// back. The turn that named a session was doing exactly that.
#[test]
fn changing_one_field_does_not_undo_what_landed_meanwhile() {
    let (_d, s) = tmp_store();
    let id = rook_store::new_session_id();
    s.create_session(&SessionMeta::new(id, "", "/tmp", rook_store::now_unix())).unwrap();

    // The stale read a caller would have taken before changing a field.
    let stale = s.get_session(id).unwrap().unwrap();
    for i in 0..4 {
        s.append_event(id, NewEvent::new(EventKind::UserMessage, Kind::Message, format!("{i}").as_bytes()))
            .unwrap();
    }
    let busy = s.get_session(id).unwrap().unwrap();
    assert_eq!(busy.event_count, 4, "the events have to have landed for this to test anything");
    assert!(busy.event_count > stale.event_count);

    s.update_session(id, |meta| meta.title = "named later".into()).unwrap();

    let after = s.get_session(id).unwrap().unwrap();
    assert_eq!(after.title, "named later", "the change is applied");
    assert_eq!(after.event_count, 4, "and nothing else is rolled back to what the reader saw");
    assert_eq!(after.next_seq, busy.next_seq);

    assert!(!s.update_session(rook_store::new_session_id(), |_| {}).unwrap(), "a session that is not there");
}

/// Events are no longer flushed to disk one at a time — a flush is eight
/// milliseconds and a two-hundred-step turn writes four hundred events — so
/// something else has to put them there. Closing the store is that something,
/// and this is the claim that it happens: `rook run` is one turn and then an
/// exit, and nothing else would have.
#[test]
fn a_session_is_on_disk_after_the_store_is_closed() {
    let dir = tempfile::tempdir().unwrap();
    let session = rook_store::new_session_id();
    // Past the count that forces one anyway, so what is being tested is the
    // close and not a flush that had already happened for another reason.
    let events = 300;
    assert!(events < 2 * 256, "and not so far past it that most of them were flushed regardless");

    {
        let store = Store::open(dir.path()).unwrap();
        store
            .create_session(&SessionMeta::new(session, "closing", "/tmp/ws", rook_store::now_unix()))
            .unwrap();
        for i in 0..events {
            store
                .append_event(session, NewEvent::new(EventKind::AssistantMessage, Kind::Message, &message(i)))
                .unwrap();
        }
    }

    let reopened = Store::open(dir.path()).unwrap();
    let read_back = reopened.events(session, 0, usize::MAX).unwrap();
    assert_eq!(read_back.len(), events, "every event written before the close is still there");
    let meta = reopened.get_session(session).unwrap().expect("the session itself survived");
    assert_eq!(meta.event_count, events as u64, "and the session's own count agrees");
}

/// The other half of the same claim, and the one a person would feel: a
/// checkpoint is what a rewind returns to, so it is on the disk before the work
/// that follows it. redb makes an immediate commit durable along with
/// everything committed before it, so this also puts the turn that led up to
/// the checkpoint beyond a power cut.
#[test]
fn a_checkpoint_does_not_wait_for_anything_to_be_written() {
    let dir = tempfile::tempdir().unwrap();
    let session = rook_store::new_session_id();
    let store = Store::open(dir.path()).unwrap();
    store
        .create_session(&SessionMeta::new(session, "checkpointing", "/tmp/ws", rook_store::now_unix()))
        .unwrap();

    for i in 0..10 {
        store
            .append_event(session, NewEvent::new(EventKind::AssistantMessage, Kind::Message, &message(i)))
            .unwrap();
    }
    // The precondition, and it is the whole point: these ten are what a power
    // cut would take. Without it the assertion below passes on a store that
    // flushes everything, which is the behaviour being changed.
    assert_eq!(store.not_on_disk_yet(), 10, "ordinary events wait");

    store.append_event(session, NewEvent::new(EventKind::Checkpoint, Kind::Message, b"{}")).unwrap();
    assert_eq!(store.not_on_disk_yet(), 0, "and a checkpoint takes them all with it");

    assert_eq!(store.events(session, 0, usize::MAX).unwrap().len(), 11, "ten steps and the checkpoint");
}

#[test]
fn retraining_preserves_every_generation_after_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let mut objects = Vec::new();
    {
        let store = Store::open(dir.path()).unwrap();
        for generation in 0..3 {
            let samples: Vec<_> = (0..100).map(|n| message(generation * 1000 + n)).collect();
            assert!(store.dicts().train(Kind::Message, &samples, 4096).unwrap() > 0);
            let data = message(generation * 1000 + 500);
            let id = store.put(Kind::Message, &data).unwrap();
            assert_eq!(store.stat_object(&id).unwrap().unwrap().codec, rook_store::codec::CODEC_ZSTD_DICT);
            objects.push((id, data));
        }
    }
    let store = Store::open(dir.path()).unwrap();
    for (id, data) in objects {
        assert_eq!(store.get(&id).unwrap(), data);
    }
}

#[test]
fn resubmitting_known_bytes_repairs_an_unreadable_dedup_hit() {
    let dir = tempfile::tempdir().unwrap();
    let data = message(12345);
    let id;
    {
        let store = Store::open(dir.path()).unwrap();
        let samples: Vec<_> = (0..100).map(message).collect();
        store.dicts().train(Kind::Message, &samples, 4096).unwrap();
        id = store.put(Kind::Message, &data).unwrap();
        assert_eq!(store.stat_object(&id).unwrap().unwrap().codec, rook_store::codec::CODEC_ZSTD_DICT);
    }
    std::fs::remove_file(dir.path().join("dicts/message.zdict")).unwrap();
    let store = Store::open(dir.path()).unwrap();
    assert!(store.get(&id).is_err());
    assert_eq!(store.put(Kind::Message, &data).unwrap(), id);
    assert_eq!(store.get(&id).unwrap(), data);
}

#[test]
fn scheduled_training_does_not_replace_existing_dictionaries() {
    let (_dir, store) = tmp_store();
    for n in 0..100 {
        store.put(Kind::Message, &message(n)).unwrap();
    }
    assert!(!store.train_missing_dictionaries(100, 4096).unwrap().is_empty());
    let before = store.dicts().get(Kind::Message).unwrap();
    for n in 100..200 {
        store.put(Kind::Message, &message(n)).unwrap();
    }
    assert!(store.train_missing_dictionaries(200, 4096).unwrap().is_empty());
    assert_eq!(store.dicts().get(Kind::Message).unwrap(), before);
}

#[test]
fn gc_does_not_sweep_when_a_live_container_cannot_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let child;
    {
        let store = Store::open(dir.path()).unwrap();
        child = store.put(Kind::FileBlob, b"must survive").unwrap();
        let samples: Vec<_> = (0..100).map(message).collect();
        store.dicts().train(Kind::Snapshot, &samples, 4096).unwrap();
        let parent = store.put(Kind::Snapshot, &message(1000)).unwrap();
        assert_eq!(store.stat_object(&parent).unwrap().unwrap().codec, rook_store::codec::CODEC_ZSTD_DICT);
        store.set_ref("checkpoint", &parent).unwrap();
    }
    std::fs::remove_file(dir.path().join("dicts/snapshot.zdict")).unwrap();
    let store = Store::open(dir.path()).unwrap();
    let expand = |_: Kind, _: &[u8]| vec![child];
    assert!(
        store
            .gc(&rook_store::GcOptions { min_age_secs: 0, expand: Some(&expand), ..Default::default() })
            .is_err()
    );
    assert_eq!(store.get(&child).unwrap(), b"must survive");
}

#[test]
fn checkpoint_order_survives_forks_and_is_collected_with_its_session() {
    let (_dir, store) = tmp_store();
    let session = rook_store::new_session_id();
    store.create_session(&SessionMeta::new(session, "original", "/tmp", rook_store::now_unix())).unwrap();
    store.append_event(session, NewEvent::new(EventKind::Checkpoint, Kind::Snapshot, b"{}")).unwrap();
    let key = format!("checkpoint-order/{session}/0");
    let order = store.kv_get(&key).unwrap().unwrap();
    let fork = rook_store::new_session_id();
    store.fork_session(session, fork, 1, "copy").unwrap();
    let fork_key = format!("checkpoint-order/{fork}/0");
    assert_eq!(store.kv_get(&fork_key).unwrap(), Some(order));
    store.delete_session(session).unwrap();
    assert!(store.kv_get(&key).unwrap().is_none());
    assert!(store.kv_get(&fork_key).unwrap().is_some());
}
#[test]
fn a_legacy_store_upgrades_its_format_marker_before_retraining() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("format.json"), br#"{"format":1}"#).unwrap();
    let store = Store::open(dir.path()).unwrap();
    let marker: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("format.json")).unwrap()).unwrap();
    assert_eq!(marker["format"], 4);
    let id = store.put(Kind::Message, b"still readable").unwrap();
    assert_eq!(store.get(&id).unwrap(), b"still readable");
}

#[test]
fn malformed_format_markers_are_errors_without_panics_or_rewrites() {
    for marker in ["42", "null", "{}", r#"{"format":4294967297}"#] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("format.json");
        std::fs::write(&path, marker).unwrap();
        assert!(Store::open(dir.path()).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), marker);
    }
}

#[test]
fn paged_reads_verify_whole_objects_across_codecs_and_dictionary_generations() {
    let (_dir, store) = tmp_store();
    let cases = [b"short".to_vec(), noise(300_000, 27), b"a long result\n".repeat(30_000)];
    for body in cases {
        let id = store.put(Kind::ToolResult, &body).unwrap();
        for offset in [0, body.len() / 2, body.len()] {
            assert_eq!(
                store.get_range(&id, offset as u64, 71).unwrap(),
                body[offset..(offset + 71).min(body.len())]
            );
        }
        assert!(store.get_range(&id, body.len() as u64 + 1, 1).is_err());
        let (head, tail) = store.get_ends(&id, 71, 93).unwrap();
        assert_eq!(head, body[..body.len().min(71)]);
        assert_eq!(tail, body[body.len().saturating_sub(93)..]);
        assert_eq!(store.get_ends(&id, 0, 0).unwrap(), (vec![], vec![]));
    }
    let first: Vec<_> = (0..100).map(message).collect();
    store.dicts().train(Kind::Message, &first, 4096).unwrap();
    let body = message(123);
    let id = store.put(Kind::Message, &body).unwrap();
    assert_eq!(store.stat_object(&id).unwrap().unwrap().codec, 2);
    let next: Vec<_> = (1000..1100).map(message).collect();
    store.dicts().train(Kind::Message, &next, 4096).unwrap();
    assert_eq!(store.get_range(&id, 5, 91).unwrap(), body[5..96]);
    assert_eq!(store.get_ends(&id, 5, 7).unwrap(), (body[..5].to_vec(), body[body.len() - 7..].to_vec()));
    let external = noise(2 * 1024 * 1024, 99);
    let id = store.put(Kind::Other, &external).unwrap();
    assert!(store.stat_object(&id).unwrap().unwrap().external);
    assert_eq!(store.get_range(&id, 75_000, 500).unwrap(), external[75_000..75_500]);
    assert_eq!(
        store.get_ends(&id, 5, 7).unwrap(),
        (external[..5].to_vec(), external[external.len() - 7..].to_vec())
    );
    let hex = id.to_hex();
    let path = store.root().join("objects").join(&hex[..2]).join(&hex[2..4]).join(&hex);
    let mut broken = std::fs::read(&path).unwrap();
    let end = broken.len() - 1;
    broken[end] ^= 0xff;
    std::fs::write(&path, broken).unwrap();
    assert!(
        store.get_range(&id, 0, 10).is_err(),
        "corruption outside the requested page must also be detected"
    );
    assert!(store.get_ends(&id, 5, 7).is_err());
}

/// Retraining must not make what is already written unreadable.
///
/// It did. Training overwrote `<kind>.zdict` in place while an object recorded
/// only that it had used *a* dictionary and never which one, so every object
/// written under the previous one stopped decoding — and a daemon left running
/// retrains every twenty-four hours, which made it a standing arrangement to
/// destroy whatever had been written since the last time. On one real store it
/// took 2,942 objects of 4,108: seventy-two per cent of an agent's memory,
/// reported by `store verify` as `Dictionary mismatch` and by everything else
/// as nothing at all. The comment above the code said the opposite, in two
/// places, and had said it since the beginning.
#[test]
fn an_object_written_under_an_earlier_dictionary_still_reads_after_retraining() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    for i in 0..400 {
        s.put(Kind::Message, &message(i)).unwrap();
    }
    s.retrain_dictionaries(400, 16 * 1024).unwrap();

    // Written under the first dictionary, and large enough that it is actually
    // compressed with one rather than stored verbatim.
    let under_the_first = message(1_000);
    assert!(under_the_first.len() > 64, "a payload this small would be kept raw and prove nothing");
    let id = s.put(Kind::Message, &under_the_first).unwrap();
    let first = std::fs::read(dir.path().join("dicts/message.zdict")).unwrap();

    // Samples of a different shape, so the second dictionary is a different
    // one — otherwise a dictionary that happened to be identical would carry
    // the test.
    for i in 0..400 {
        s.put(Kind::Message, format!("{{\"note\":\"{}\",\"n\":{i}}}", "s".repeat(200)).as_bytes()).unwrap();
    }
    s.retrain_dictionaries(800, 16 * 1024).unwrap();
    let second = std::fs::read(dir.path().join("dicts/message.zdict")).unwrap();
    assert_ne!(first, second, "the dictionary has to have changed or nothing was put at risk");

    // Reopened, which is the whole of it. A store that has been running keeps
    // the replaced dictionary in memory and reads its own history back
    // whatever is on disk — so the loss only shows in the next process, which
    // is why a daemon retraining at three in the morning was noticed days
    // later by a session that would not display. This test read the store it
    // had just written until it was made to reopen it, and passed with the
    // code it was testing deleted.
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    assert_eq!(
        s.get(&id).unwrap(),
        under_the_first,
        "an object written under the dictionary that was replaced still reads"
    );
    assert!(s.verify().unwrap().is_empty(), "and so does everything else in the store");
}

/// Set a store up the way the defect left one: an object compressed with a
/// dictionary that was then overwritten and not kept.
fn store_with_a_lost_dictionary(dir: &std::path::Path) -> ObjectId {
    let s = Store::open(dir).unwrap();
    for i in 0..400 {
        s.put(Kind::Message, &message(i)).unwrap();
    }
    s.retrain_dictionaries(400, 16 * 1024).unwrap();
    let id = s.put(Kind::Message, &message(1_000)).unwrap();
    for i in 0..400 {
        s.put(Kind::Message, format!("{{\"note\":\"{}\",\"n\":{i}}}", "s".repeat(200)).as_bytes()).unwrap();
    }
    s.retrain_dictionaries(800, 16 * 1024).unwrap();
    drop(s);
    // What the overwrite did, done by hand: the replaced dictionary is gone
    // and only the current one is left.
    std::fs::remove_file(dir.join("dicts/message.1.zdict")).unwrap();
    id
}

/// Reachable and useless is a state ordinary collection cannot reach: every one
/// of these is named by a live event, and mark-and-sweep asks only whether
/// anything still names an object. What it cannot ask is whether the bytes
/// still mean anything.
#[test]
fn an_object_no_dictionary_can_decode_any_more_is_collected() {
    let dir = tempfile::tempdir().unwrap();
    let id = store_with_a_lost_dictionary(dir.path());

    let s = Store::open(dir.path()).unwrap();
    // Written after the surviving dictionary, so it is the control: whatever is
    // collected, this must still read.
    let still_good = s.put(Kind::Message, &message(2_000)).unwrap();

    // The precondition, and the whole reason this is safe to delete: the store
    // has a dictionary for this kind and it does not decode these.
    assert!(
        matches!(s.get(&id), Err(rook_store::StoreError::Undecodable { .. })),
        "the object has to be undecodable or there is nothing to collect"
    );
    let lost = s.verify().unwrap().len() as u64;
    // Everything written under the replaced dictionary, not only the one asked
    // about — which is what the defect did to a real store, and worth having
    // the number say so rather than testing a single object.
    assert!(lost > 1, "a retraining takes everything written under the old one, not one object");

    let (removed, freed) = s.collect_undecodable(false).unwrap();
    assert_eq!(removed, lost, "exactly what `verify` was reporting, and nothing else");
    assert!(freed > 0, "and their bytes are freed: {freed}");
    assert!(
        matches!(s.get(&id), Err(rook_store::StoreError::MissingObject(_))),
        "what named one now reads as gone rather than as broken"
    );
    assert_eq!(s.get(&still_good).unwrap(), message(2_000), "and what could be read still can be");
    assert!(s.verify().unwrap().is_empty(), "and the store verifies clean");
}

/// The other half, and the one that matters more. A dictionary missing from
/// disk is a file somebody can put back; deleting the data instead would be
/// the same mistake again, pointing the other way.
#[test]
fn an_object_whose_dictionary_is_only_missing_from_disk_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let id = store_with_a_lost_dictionary(dir.path());
    std::fs::remove_file(dir.path().join("dicts/message.zdict")).unwrap();

    let s = Store::open(dir.path()).unwrap();
    assert!(s.get(&id).is_err(), "nothing can be read without the dictionary");
    let (removed, _) = s.collect_undecodable(false).unwrap();
    assert_eq!(removed, 0, "and nothing is deleted for it: the file can be put back");
}

#[test]
fn state_only_session_transactions_cannot_outlive_a_deleted_session() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let session = rook_store::new_session_id();
    let key = format!("message-queue/{session:032x}");
    assert!(store.append_events_with_values(session, [], &[(&key, b"pending")]).is_err());
    assert!(store.kv_get(&key).unwrap().is_none());
    store.create_session(&rook_store::SessionMeta::new(session, "queue", "/tmp", 0)).unwrap();
    store.append_events_with_values(session, [], &[(&key, b"pending")]).unwrap();
    assert_eq!(store.not_on_disk_yet(), 0);
    let meta = store.get_session(session).unwrap().unwrap();
    assert_eq!(meta.event_count, 0);
    assert!(meta.updated_at > 0);
    store.delete_session(session).unwrap();
    assert!(store.append_events_with_values(session, [], &[(&key, b"late")]).is_err());
    assert!(store.kv_get(&key).unwrap().is_none());
}

#[test]
fn failed_multi_event_admission_rolls_back_queue_goal_and_execution_values() {
    let (_dir, store) = tmp_store();
    let session = rook_store::new_session_id();
    store.create_session(&SessionMeta::new(session, "follow-up", "/tmp", rook_store::now_unix())).unwrap();
    store.kv_set("queue", b"reserved").unwrap();
    store.kv_set("goal", b"old").unwrap();
    let result = store.append_events_with_receipt(
        session,
        [
            NewEvent::new(EventKind::Note, Kind::Message, b"goal").label("goal"),
            NewEvent::new(EventKind::UserMessage, Kind::Message, b"prompt"),
        ],
        "execution",
        &[("queue", b"accepted"), ("goal", b"new")],
        |[note, prompt]| {
            assert_eq!((note, prompt), (0, 1));
            Err(rook_store::StoreError::Encoding("injected failure".into()))
        },
    );
    assert!(result.is_err());
    assert!(store.events(session, 0, 10).unwrap().is_empty());
    assert_eq!(store.kv_get("queue").unwrap().unwrap(), b"reserved");
    assert_eq!(store.kv_get("goal").unwrap().unwrap(), b"old");
    assert!(store.kv_get("execution").unwrap().is_none());
    assert_eq!(store.get_session(session).unwrap().unwrap().next_seq, 0);
}

#[test]
fn grown_encoded_objects_refuse_whole_and_paged_reads_at_the_recorded_input_bound() {
    let (_dir, store) = tmp_store();
    let original = noise(2 * 1024 * 1024, 99);
    let id = store.put(Kind::Other, &original).unwrap();
    let meta = store.stat_object(&id).unwrap().unwrap();
    assert!(meta.external);
    let hex = id.to_hex();
    let path = store.root().join("objects").join(&hex[..2]).join(&hex[2..4]).join(&hex);
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(&vec![b'X'; 65536]).unwrap();
    drop(file);
    assert!(
        std::fs::metadata(&path).unwrap().len() > meta.size_stored,
        "actual encoded input must exceed its saved bound"
    );
    for result in [store.get(&id), store.get_range(&id, 0, 16)] {
        let message = result.unwrap_err().to_string();
        assert!(message.contains("encoded payload length differs"), "{message}");
    }
}

#[test]
fn first_prompt_and_model_selection_commit_or_roll_back_together() {
    let (_dir, store) = tmp_store();
    let create = |id, key, field, limit| {
        store.create_session_with_companion_once(
            &SessionMeta::new(id, "new", "/workspace", 0),
            key,
            b"receipt",
            7,
            Some((field, b"choice", limit)),
        )
    };
    assert!(create(1, "prompt", "selection", 5).is_err());
    assert!(store.get_session(1).unwrap().is_none());
    assert!(store.kv_get("prompt").unwrap().is_none());
    assert!(store.kv_get("selection").unwrap().is_none());
    assert_eq!(create(1, "prompt", "selection", 6).unwrap(), None);
    assert_eq!(store.kv_get("selection").unwrap().unwrap(), b"choice");
    assert_eq!(create(2, "prompt", "unused", 6).unwrap().unwrap(), b"receipt");
    assert!(store.kv_get("unused").unwrap().is_none());
    assert!(create(2, "other", "selection", 6).is_err());
    assert!(store.kv_get("other").unwrap().is_none());
    assert!(store.get_session(2).unwrap().is_none());
}

#[test]
fn phone_boundaries_commit_with_prompts_and_follow_fork_prefixes() {
    use rook_store::{
        EventKind, Kind, NewEvent, SessionMeta, Store, StoreError,
        replay::{ATTACHMENTS, Boundary, LOCAL, PHONE},
    };
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.create_session(&SessionMeta::new(1, "session", "/owned", 0)).unwrap();
    let prompt = |label| NewEvent::new(EventKind::UserMessage, Kind::Message, b"text").label(label);
    store.append_event(1, prompt("")).unwrap();
    let failure = store.append_event_with_receipt(1, prompt(PHONE), "receipt", |_| {
        Err(StoreError::Encoding("rollback".into()))
    });
    assert!(failure.is_err());
    assert_eq!(store.replay_boundary(1).unwrap(), Boundary::default());
    store.append_event(1, prompt(PHONE)).unwrap();
    store.append_event(1, prompt("while running")).unwrap();
    assert!(store.replay_boundary(1).unwrap().phone);
    let local = store.append_event(1, prompt(LOCAL)).unwrap();
    store.append_event(1, prompt("")).unwrap();
    store.append_event(1, prompt(PHONE)).unwrap();
    let last = store.append_event(1, prompt(ATTACHMENTS)).unwrap();
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(store.replay_boundary(1).unwrap(), Boundary { phone: false, from: last });
    for (id, cut, phone, from) in
        [(2, 1, false, 0), (3, local, true, 0), (4, local + 1, false, local), (5, last, true, local)]
    {
        store.fork_session(1, id, cut, "branch").unwrap();
        assert_eq!(store.replay_boundary(id).unwrap(), Boundary { phone, from });
    }
    store.delete_session(1).unwrap();
    assert_eq!(store.replay_boundary(1).unwrap(), Boundary::default());
}

#[test]
fn branch_companion_survives_reopen_and_conflicting_destination() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.create_session(&SessionMeta::new(1, "session", "/owned", 0)).unwrap();
    let key = "execution/00000000000000000000000000000002";
    store
        .fork_session_with(1, 2, 0, "protected", |tags| tags.push("protected".into()), Some((key, b"check")))
        .unwrap();
    assert!(store.fork_session_with(1, 2, 0, "other", |tags| tags.clear(), Some((key, b"replace"))).is_err());
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    let child = store.get_session(2).unwrap().unwrap();
    assert_eq!(child.title, "protected");
    assert_eq!(child.tags, ["protected"]);
    assert_eq!(store.kv_get(key).unwrap().unwrap(), b"check");
    assert!(store.get_session(1).unwrap().unwrap().tags.is_empty());
}
