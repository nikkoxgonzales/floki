//! Executable invariant proofs and property-based regression tests for every
//! historical and newly discovered bug in `floki-core`.
//!
//! Uses a deterministic seeded xorshift64 PRNG (zero external dependencies) so
//! failures are 100% reproducible.

use std::collections::{HashMap, HashSet};

use floki_core::fold::fold;
use floki_core::{
    count, parse, prev_reusable, search_paged, Index, IndexEvent, SearchOptions, Sort, Volume,
    DIRECTORY, TOMBSTONE,
};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn range(&mut self, n: usize) -> usize {
        (self.next_u64() as usize) % n
    }
    fn pick<'a, T>(&mut self, slice: &'a [T]) -> &'a T {
        &slice[self.range(slice.len())]
    }
}

fn test_volume(letter: char, root_frn: u64) -> Volume {
    Volume {
        letter,
        guid: [0; 16],
        journal_id: 1,
        next_usn: 0,
        root_frn,
        enabled: true,
        monitor: true,
    }
}

fn build_rich_index(seed: u64, n_files: usize, finalize: bool) -> Index {
    let mut rng = Rng::new(seed);
    let mut ix = Index::new();
    let v_c = ix.add_volume(test_volume('C', 5));
    let v_d = ix.add_volume(test_volume('D', 5));
    let vols = [v_c, v_d];
    ix.push(v_c, 5, 5, "", DIRECTORY);
    ix.push(v_d, 5, 5, "", DIRECTORY);

    let dir_names = [
        "Users", "Program Files", "src", "docs", "Windows", "Archive", "Café", "Build,v2",
    ];
    let stems = [
        "alpha", "beta", "gamma", "delta", "mid100", "Windows", "report", "readme", "main",
        "café", "straße", "İstanbul", "\u{212A}elvin", "doc", "ext", "path", "parent", "c",
        "file with spaces", "comma,file",
    ];
    let exts = [
        "", ".rs", ".txt", ".md", ".log", ".exe", ".dll", ".RS", ".Txt", ".tar.gz",
        ".verylongextension",
    ];

    let mut dirs_per_vol: [Vec<u64>; 2] = [vec![5], vec![5]];
    let mut next_frn = 100u64;

    for vi in 0..2 {
        for _ in 0..12 {
            let parent = *rng.pick(&dirs_per_vol[vi]);
            let name = format!("{}_{}", rng.pick(&dir_names), next_frn % 7);
            let frn = next_frn;
            next_frn += 1;
            ix.push(vols[vi], frn, parent, &name, DIRECTORY);
            dirs_per_vol[vi].push(frn);
        }
    }

    for i in 0..n_files {
        let vi = rng.range(2);
        let parent = *rng.pick(&dirs_per_vol[vi]);
        let stem = rng.pick(&stems);
        let ext = rng.pick(&exts);
        let name = format!("{stem}_{i}{ext}");
        let frn = next_frn;
        next_frn += 1;
        ix.push(vols[vi], frn, parent, &name, 0);
    }

    if finalize {
        ix.finalize();
    }
    ix
}

/// I1 + I2 + I3 + I7: Structural invariants under randomized live mutations,
/// compact, finalize, and remove_volume.
#[test]
fn prop_structural_invariants_under_live_mutations() {
    let mut rng = Rng::new(0xF10C_1A55);
    let mut ix = Index::new();
    let v0 = ix.add_volume(test_volume('C', 5));
    let v1 = ix.add_volume(test_volume('D', 5));
    let mut oracle: HashMap<(u8, u64), (u64, String, u16)> = HashMap::new();
    ix.push(v0, 5, 5, "", DIRECTORY);
    ix.push(v1, 5, 5, "", DIRECTORY);
    oracle.insert((v0, 5), (5, String::new(), DIRECTORY));
    oracle.insert((v1, 5), (5, String::new(), DIRECTORY));

    for frn in 10u64..80 {
        let vol = if frn % 2 == 0 { v0 } else { v1 };
        let flags = if frn < 20 { DIRECTORY } else { 0 };
        let name = format!("init_{frn}.rs");
        ix.push(vol, frn, 5, &name, flags);
        oracle.insert((vol, frn), (5, name, flags));
    }
    ix.finalize();

    let mut next_frn = 100u64;
    let mut last_epoch = ix.epoch();

    for step in 0..250 {
        let vol = if rng.range(2) == 0 { v0 } else { v1 };
        match rng.range(6) {
            0 | 1 => {
                let frn = next_frn;
                next_frn += 1;
                let name = format!("live_{step}_{}.txt", rng.range(10));
                let flags = if rng.range(5) == 0 { DIRECTORY } else { 0 };
                ix.apply(vol, IndexEvent::Create { frn, parent_frn: 5, name: &name, flags });
                oracle.insert((vol, frn), (5, name, flags));
            }
            2 => {
                let keys: Vec<u64> = oracle.keys().filter(|(v, f)| *v == vol && *f != 5).map(|(_, f)| *f).collect();
                if !keys.is_empty() {
                    let frn = keys[rng.range(keys.len())];
                    ix.apply(vol, IndexEvent::Delete { frn });
                    oracle.remove(&(vol, frn));
                }
            }
            3 => {
                let keys: Vec<u64> = oracle.keys().filter(|(v, f)| *v == vol && *f != 5).map(|(_, f)| *f).collect();
                if !keys.is_empty() {
                    let frn = keys[rng.range(keys.len())];
                    let new_name = format!("renamed_{step}.md");
                    let flags = oracle[&(vol, frn)].2;
                    ix.apply(vol, IndexEvent::Rename { frn, parent_frn: 5, name: &new_name });
                    oracle.insert((vol, frn), (5, new_name, flags));
                }
            }
            4 => {
                let _ = ix.compact();
                assert!(ix.epoch() > last_epoch, "compact must advance epoch (I7)");
                last_epoch = ix.epoch();
            }
            _ => {
                ix.finalize();
            }
        }

        let arena_len = ix.names.as_bytes().len();
        for (idx, e) in ix.entries.iter().enumerate() {
            let end = e.name_off as usize + e.name_len as usize;
            assert!(end <= arena_len, "I1 violated: entry {idx} name exceeds arena");
            if e.flags & TOMBSTONE == 0 {
                let s = ix.name(idx as u32).expect("I1 violated: invalid UTF-8");
                assert_eq!(s.len(), e.name_len as usize);
            }
        }

        for (&(v, frn), (_, want_name, _)) in &oracle {
            let id = ix.lookup(v, frn).expect("I2 violated: live FRN missing from lookup");
            assert_eq!(ix.name(id).unwrap(), want_name, "I2 violated: wrong name for ({v}, {frn})");
            assert_eq!(ix.entries[id as usize].flags & TOMBSTONE, 0, "I2 violated: lookup returned tombstone");
        }

        let live_count = ix.entries.iter().filter(|e| e.flags & TOMBSTONE == 0).count();
        assert_eq!(live_count, oracle.len(), "I3 violated: live count mismatch at step {step}");
    }

    let before_epoch = ix.epoch();
    let removed = ix.remove_volume('D');
    assert!(removed);
    assert!(ix.epoch() > before_epoch, "remove_volume must advance epoch (I7)");
    for &(v, frn) in oracle.keys() {
        if v == v0 {
            assert!(ix.lookup(v, frn).is_some(), "C: entry must survive removing D:");
        }
    }
}

/// I4: Fast-path search (ArenaPlan, ExtSet, TopK, scan_or_union, PathMemo,
/// search_name_merge, count) matches full collect+sort oracle bit-for-bit.
#[test]
fn prop_fast_paths_match_full_oracle() {
    let queries = [
        "", "alpha", "mid100", "case:Windows", "case:windows", "ext:rs", "ext:txt",
        "ext:rs,txt,md,log", "ext:verylongextension", "ext:rs,verylongextension",
        "*.rs", "*.txt", "alpha*", "*_1.rs", "a*1*.rs",
        "regex:^alpha_[0-9]+\\.rs$", "regex:(?i)windows",
        "path:src", "path:Program Files", "path:Build,v2",
        "parent:C:\\", "parent:D:\\", "C:", "D:",
        "file: alpha", "folder: src", "alpha|beta", "ext:rs|ext:md", "!ext:rs",
        "alpha !beta", "(alpha|beta) ext:rs,txt",
        "café", "CAFÉ", "kelvin", "k", "straße", "istanbul", "doc:",
        "file with spaces", "comma,file",
    ];

    for finalize in [true, false] {
        let mut ix = build_rich_index(0x5EED_1001, 450, finalize);
        for disable_d in [false, true] {
            if disable_d {
                ix.set_volume_enabled('D', false);
            }
            for &qs in &queries {
                let q = parse(qs);
                for sort in [Sort::NameAsc, Sort::NameDesc] {
                    let full = search_paged(&ix, &q, &SearchOptions::new(0, 0, sort), None);
                    let cnt = count(&ix, &q, None);
                    assert_eq!(cnt, full.total, "I4 count mismatch for {qs:?} (finalize={finalize}, disable_d={disable_d})");
                    assert_eq!(full.hits.len() as u64, full.total);

                    for &(offset, max) in &[(0u32, 10u32), (0, 100), (5, 25), (50, 50), (1000, 10)] {
                        let page = search_paged(&ix, &q, &SearchOptions::new(max, offset, sort), None);
                        assert_eq!(page.total, full.total, "I4 total mismatch for {qs:?}");
                        let want: Vec<_> = full.hits.iter().skip(offset as usize).take(max as usize).copied().collect();
                        assert_eq!(page.hits, want, "I4 page mismatch for {qs:?} sort={sort:?} off={offset} max={max}");
                    }
                }
            }
        }
    }
}

/// I5 (Regression for Bug #2 + past OR/operator-word bugs):
/// Whenever prev_reusable(prev_q, next_q) returns true, narrowing next_q against
/// prev_hits MUST equal a full scan.
#[test]
fn prop_prev_reusable_is_sound() {
    let ix = build_rich_index(0xBAD_C0DE, 250, true);
    let prefixes = [
        "c", "d", "ext", "path", "parent", "file", "folder", "doc", "pic", "case", "regex",
        "alpha", "a", "rs", "txt", "alpha beta", "foo",
    ];
    let suffixes = [
        "", ":", ":rs", ":src", ":C:\\", " ", " beta", "|beta", "|ext:md", "*rs", "?rs",
        "!beta", ") beta", " !alpha", " ext:rs", " path:src", "2", ".rs",
    ];

    for &p in &prefixes {
        for &s in &suffixes {
            let next_q = format!("{p}{s}");
            let qp = parse(p);
            let qn = parse(&next_q);
            if !prev_reusable(&qp, &qn) {
                continue;
            }
            let opts = SearchOptions::new(0, 0, Sort::NameAsc);
            let prev_res = search_paged(&ix, &qp, &opts, None);
            let narrowed = search_paged(&ix, &qn, &opts, Some(&prev_res.hits));
            let full = search_paged(&ix, &qn, &opts, None);
            assert_eq!(
                narrowed.hits, full.hits,
                "I5 soundness violation: prev_reusable({p:?}, {next_q:?}) == true but narrowed != full"
            );
        }
    }

    for (p, n) in [
        ("c", "c:"), ("C", "C:"), ("ext", "ext:rs"), ("path", "path:src"),
        ("parent", "parent:C:\\"), ("doc", "doc:"), ("a", "a*"), ("a", "a?"), ("a", "a|b"),
    ] {
        assert!(!prev_reusable(&parse(p), &parse(n)), "must reject operator transition ({p:?} -> {n:?})");
    }
}

/// Regression for Bug #3 (resolve_folder on dirty index & disabled volume)
/// and Bug #4 (Node::uses_path includes Parent).
#[test]
fn prop_parent_filter_dirty_index_and_uses_path() {
    let q = parse(r"parent:C:\");
    assert!(q.root.uses_path(), "Bug #4: parent: must report uses_path() == true");

    let mut ix = Index::new();
    let vc = ix.add_volume(test_volume('C', 5));
    let vd = ix.add_volume(test_volume('D', 5));
    ix.push(vc, 5, 5, "", DIRECTORY);
    ix.push(vd, 5, 5, "", DIRECTORY);
    ix.push(vc, 10, 5, "direct_c.txt", 0);
    ix.push(vc, 11, 5, "sub", DIRECTORY);
    ix.push(vc, 12, 11, "nested_c.txt", 0);
    ix.push(vd, 20, 5, "direct_d.txt", 0);
    assert!(!ix.by_name_is_fresh());

    let opts = SearchOptions::new(0, 0, Sort::NameAsc);
    let res_c = search_paged(&ix, &parse(r"parent:C:\"), &opts, None);
    let names_c: HashSet<_> = res_c.hits.iter().map(|h| ix.name(h.id).unwrap()).collect();
    assert_eq!(names_c, HashSet::from(["direct_c.txt", "sub"]));

    let res_sub = search_paged(&ix, &parse(r"parent:C:\sub"), &opts, None);
    let names_sub: HashSet<_> = res_sub.hits.iter().map(|h| ix.name(h.id).unwrap()).collect();
    assert_eq!(names_sub, HashSet::from(["nested_c.txt"]));

    ix.set_volume_enabled('D', false);
    let res_d = search_paged(&ix, &parse(r"parent:D:\"), &opts, None);
    assert_eq!(res_d.total, 0, "Bug #3: disabled volume must not match parent:D:\\");
}

/// I6: Index::path must always terminate even when parent_frn forms cycles.
#[test]
fn prop_path_terminates_on_arbitrary_cycles() {
    let mut ix = Index::new();
    let v = ix.add_volume(test_volume('C', 5));
    ix.push(v, 5, 5, "", DIRECTORY);
    ix.push(v, 10, 10, "self_loop", DIRECTORY);
    ix.push(v, 20, 21, "a", DIRECTORY);
    ix.push(v, 21, 20, "b", DIRECTORY);
    for k in 0..5u64 {
        ix.push(v, 30 + k, 30 + ((k + 1) % 5), &format!("c{k}"), DIRECTORY);
    }
    ix.push(v, 40, 30, "leaf.txt", 0);
    ix.finalize();

    for id in 0..ix.entries.len() as u32 {
        let p = ix.path(id);
        assert!(!p.is_empty());
    }
}

/// Fuzz query::parse with 500 adversarial random strings: must never panic.
#[test]
fn prop_query_parser_never_panics() {
    let mut rng = Rng::new(0x1234_5678);
    let alphabet = [
        "a", " ", "|", "!", "(", ")", "\"", ":", "*", "?", "\\", "/", "ext:", "path:",
        "parent:", "regex:", "case:", "doc:", "C:", "café", "\u{212A}", "ß",
    ];
    for _ in 0..500 {
        let len = rng.range(40);
        let mut s = String::new();
        for _ in 0..len {
            s.push_str(rng.pick(&alphabet));
        }
        let q = parse(&s);
        let _ = q.root.uses_path();
    }
}

/// I7 + Persistence fuzz: save/load roundtrip preserves search results and bumps epoch,
/// and truncated byte streams fail cleanly without panicking.
#[test]
fn prop_persistence_roundtrip_and_corrupt_rejection() {
    let ix = build_rich_index(0xABCD_EF01, 120, true);
    let dir = std::env::temp_dir().join(format!("floki-prop-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("index.bin");

    ix.save(&path).expect("save");
    let loaded = Index::load(&path).expect("load");
    assert!(loaded.epoch() > 0);
    assert_eq!(loaded.entries.len(), ix.entries.len());

    let opts = SearchOptions::new(0, 0, Sort::NameAsc);
    for qs in ["alpha", "ext:rs,md", "path:src", "café", "case:Windows"] {
        let q = parse(qs);
        let a = search_paged(&ix, &q, &opts, None);
        let b = search_paged(&loaded, &q, &opts, None);
        let na: Vec<_> = a.hits.iter().map(|h| fold(ix.name(h.id).unwrap())).collect();
        let nb: Vec<_> = b.hits.iter().map(|h| fold(loaded.name(h.id).unwrap())).collect();
        assert_eq!(na, nb, "roundtrip search mismatch for {qs:?}");
    }

    let raw = std::fs::read(&path).expect("read");
    for cut in [0usize, 1, 4, 16, 64, raw.len() / 2] {
        let bad_path = dir.join(format!("trunc_{cut}.bin"));
        std::fs::write(&bad_path, &raw[..cut.min(raw.len())]).unwrap();
        assert!(Index::load(&bad_path).is_err(), "truncated file at {cut} must fail");
    }

    let _ = std::fs::remove_dir_all(&dir);
}
