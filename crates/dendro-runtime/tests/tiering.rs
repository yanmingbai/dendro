//! J 三层热度（v2.10 落地）测试：准入、晋升、满 40 LRU 腾位、零调用降级/归档、
//! 复活不直跳 hot、无删除与确定性复算、gate.checked 留痕审计。

use std::collections::BTreeMap;

use dendro_runtime::tiering::{
    compute_tier_transitions, record_transitions, CapabilityHeat, CapabilityTier, TierPolicy,
    WindowStat,
};
use dendro_runtime::TraceSink;
use tempfile::tempdir;

fn cap(id: &str, current: Option<CapabilityTier>, last_ts: u64) -> CapabilityHeat {
    CapabilityHeat {
        capability_id: id.into(),
        current,
        last_call_ts_ms: last_ts,
    }
}

fn stat(calls: u64, successes: u64) -> WindowStat {
    WindowStat {
        calls,
        successes,
        ..WindowStat::default()
    }
}

#[test]
fn new_capability_enters_warm_for_observation() {
    let caps = vec![cap("cap.new", None, 0)];
    let out = compute_tier_transitions(&caps, &BTreeMap::new(), &TierPolicy::default());
    assert_eq!(out.len(), 1);
    let t = &out[0];
    assert_eq!((t.from_tier, t.to_tier), (None, CapabilityTier::Warm));
    assert!(t.reason.contains("观察期"), "{}", t.reason);
    assert_eq!((t.metrics.hot_after, t.metrics.warm_after), (0, 1));
}

#[test]
fn qualified_warm_promotes_and_corruption_blocks_promotion() {
    let caps = vec![
        cap("cap.good", Some(CapabilityTier::Warm), 10),
        cap("cap.rotten", Some(CapabilityTier::Warm), 20),
    ];
    let mut stats = BTreeMap::new();
    stats.insert("cap.good".into(), stat(7, 7));
    let mut rotten = stat(9, 9);
    rotten.open_corruption = true;
    stats.insert("cap.rotten".into(), rotten);

    let out = compute_tier_transitions(&caps, &stats, &TierPolicy::default());
    assert_eq!(
        out.len(),
        1,
        "未解决 corruption 的达标能力不得晋升: {out:?}"
    );
    let t = &out[0];
    assert_eq!(
        (&t.capability_id, t.from_tier, t.to_tier),
        (
            &"cap.good".to_string(),
            Some(CapabilityTier::Warm),
            CapabilityTier::Hot
        )
    );
    assert!(t.reason.contains("晋升"));

    // 成功率跌破门槛同样不晋升
    let mut stats2 = BTreeMap::new();
    stats2.insert("cap.good".into(), stat(10, 7)); // 0.7 < 0.9
    let out2 = compute_tier_transitions(&caps[..1], &stats2, &TierPolicy::default());
    assert!(out2.is_empty(), "成功率 0.7 < 0.9 应无迁移: {out2:?}");
}

#[test]
fn hot_full_lru_demotes_one_to_make_room_without_overflow() {
    let policy = TierPolicy::default();
    assert_eq!(policy.hot_cap, 40);
    let mut caps: Vec<CapabilityHeat> = (0..40u64)
        .map(|i| cap(&format!("hot-{i:02}"), Some(CapabilityTier::Hot), 1_000 + i))
        .collect();
    caps.push(cap("warm-riser", Some(CapabilityTier::Warm), 999_999));
    let mut stats: BTreeMap<String, WindowStat> = caps
        .iter()
        .map(|c| (c.capability_id.clone(), stat(6, 6)))
        .collect();
    // hot-00 最久未使用（LRU 键最小）

    let out = compute_tier_transitions(&caps, &stats, &policy);
    assert_eq!(out.len(), 2, "恰一条腾位降级 + 一条晋升: {out:?}");
    assert_eq!(
        (
            out[0].capability_id.as_str(),
            out[0].from_tier,
            out[0].to_tier
        ),
        ("hot-00", Some(CapabilityTier::Hot), CapabilityTier::Warm),
        "LRU（last_call 最小）先降级"
    );
    assert!(out[0].reason.contains("LRU"));
    assert_eq!(
        (
            out[1].capability_id.as_str(),
            out[1].from_tier,
            out[1].to_tier
        ),
        (
            "warm-riser",
            Some(CapabilityTier::Warm),
            CapabilityTier::Hot
        )
    );
    // 严禁超额：晋升落定后 hot 计数仍等于 cap
    assert_eq!(out[1].metrics.hot_after, 40);

    // 成功率低的候补排后（tie-break 验证）：再塞一条 5/6≈0.833 的也不越帽
    stats.insert(
        "warm-second".into(),
        stat(6, 5), // 0.833 < 0.9 → 不达标
    );
    caps.push(cap("warm-second", Some(CapabilityTier::Warm), 888_888));
    let out2 = compute_tier_transitions(&caps, &stats, &policy);
    assert_eq!(out2.len(), 2, "不达标者不追加晋升: {out2:?}");
}

#[test]
fn zero_call_demote_then_archive_and_superseded_archived() {
    let caps = vec![
        cap("hot-idle", Some(CapabilityTier::Hot), 5),
        cap("hot-dead", Some(CapabilityTier::Hot), 6),
        cap("warm-dead", Some(CapabilityTier::Warm), 7),
        cap("warm-super", Some(CapabilityTier::Warm), 8),
    ];
    let mut stats = BTreeMap::new();
    stats.insert(
        "hot-idle".into(),
        WindowStat {
            zero_call_windows: 1,
            ..Default::default()
        },
    );
    stats.insert(
        "hot-dead".into(),
        WindowStat {
            zero_call_windows: 3,
            ..Default::default()
        },
    );
    stats.insert(
        "warm-dead".into(),
        WindowStat {
            zero_call_windows: 3,
            ..Default::default()
        },
    );
    stats.insert(
        "warm-super".into(),
        WindowStat {
            superseded_by: Some("cap.v2".into()),
            ..Default::default()
        },
    );

    let out = compute_tier_transitions(&caps, &stats, &TierPolicy::default());
    let pairs: Vec<(&str, Option<CapabilityTier>, CapabilityTier)> = out
        .iter()
        .map(|t| (t.capability_id.as_str(), t.from_tier, t.to_tier))
        .collect();
    // hot-idle：连续 1 窗零调用 → 仅降级；hot-dead：两步走 hot→warm→cold，不跳层
    // warm-dead：连续 3 窗归档；warm-super：superseded_by 归档
    assert_eq!(
        pairs,
        vec![
            ("hot-dead", Some(CapabilityTier::Hot), CapabilityTier::Warm),
            ("hot-idle", Some(CapabilityTier::Hot), CapabilityTier::Warm),
            ("hot-dead", Some(CapabilityTier::Warm), CapabilityTier::Cold),
            (
                "warm-dead",
                Some(CapabilityTier::Warm),
                CapabilityTier::Cold
            ),
            (
                "warm-super",
                Some(CapabilityTier::Warm),
                CapabilityTier::Cold
            ),
        ],
        "{out:#?}"
    );
    assert!(out
        .iter()
        .all(|t| !(t.from_tier == Some(CapabilityTier::Hot) && t.to_tier == CapabilityTier::Cold)),);
}

#[test]
fn cold_revival_only_warm_never_hot_and_nothing_is_dropped() {
    let caps = vec![
        cap("cold-back", Some(CapabilityTier::Cold), 1),
        cap("cold-stay", Some(CapabilityTier::Cold), 2),
        cap("warm-ok", Some(CapabilityTier::Warm), 3),
        cap("hot-ok", Some(CapabilityTier::Hot), 4),
    ];
    let mut stats = BTreeMap::new();
    stats.insert(
        "cold-back".into(),
        WindowStat {
            revival_requested: true,
            calls: 9,
            successes: 9,
            ..Default::default()
        },
    );

    let out = compute_tier_transitions(&caps, &stats, &TierPolicy::default());
    // 复活只到 warm；且本轮不因复活后的高调用数直跳 hot（晋升通道针对既有 warm 观察期）
    let revive = out
        .iter()
        .find(|t| t.capability_id == "cold-back")
        .expect("复活迁移在场");
    assert_eq!(
        (revive.from_tier, revive.to_tier),
        (Some(CapabilityTier::Cold), CapabilityTier::Warm)
    );
    assert_eq!(
        out.iter()
            .filter(|t| t.capability_id == "cold-back")
            .count(),
        1,
        "cold 复活不得同轮直跳 hot: {out:?}"
    );
    assert!(revive.reason.contains("不直跳"));
    // 无迁移即保留：未复活的 cold 与其他层成员原状，无任何删除语义
    assert!(out
        .iter()
        .all(|t| t.to_tier != CapabilityTier::Cold || t.from_tier == Some(CapabilityTier::Warm)));

    // 确定性复算：输入乱序 → 输出逐条一致
    let mut shuffled = caps.clone();
    shuffled.reverse();
    let out2 = compute_tier_transitions(&shuffled, &stats, &TierPolicy::default());
    assert_eq!(out, out2, "同输入必同输出");
}

#[test]
fn transitions_record_gate_checked_audit_trace() {
    let dir = tempdir().unwrap();
    let caps = vec![cap("cap.new", None, 0)];
    let out = compute_tier_transitions(&caps, &BTreeMap::new(), &TierPolicy::default());

    let mut sink = TraceSink::open(dir.path().join("tier-trace.jsonl"), "tiering").unwrap();
    let ids = record_transitions(&out, "win-2026w51", &mut sink).unwrap();
    assert_eq!(ids.len(), 1);
    drop(sink);

    let raw = std::fs::read_to_string(dir.path().join("tier-trace.jsonl")).unwrap();
    assert!(raw.contains("\"gate.checked\""), "{raw}");
    assert!(raw.contains("tier.admit"), "{raw}");
    assert!(raw.contains("观察期"), "detail 含 reason: {raw}");
    assert!(raw.contains("tier-win-2026w51"), "{raw}");

    // 复用既有事件形状回读：gate.checked 的 detail 可反解析为审计 JSON
    let val: serde_json::Value = serde_json::from_str(raw.lines().next().unwrap()).unwrap();
    assert_eq!(val["gate"], "tier.admit");
    assert_eq!(val["pass"], true);
    let detail: serde_json::Value = serde_json::from_str(val["detail"].as_str().unwrap()).unwrap();
    assert_eq!(detail["capability_id"], "cap.new");
    assert_eq!(detail["from_tier"], serde_json::Value::Null);
    assert_eq!(detail["to_tier"], "warm");
    assert_eq!(detail["metrics"]["warm_after"], 1);
}
