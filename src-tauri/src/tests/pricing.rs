//! pricing 模块的单元测试（由 pricing.rs 以 `#[path]` 挂载为 `crate::pricing::tests`）：
//! 按日 / 按小时聚合，以及默认价、在线价、用户改价三层价格表的叠加与差分。

use super::*;

#[test]
fn official_urls_migrate_but_custom_sources_survive() {
    for url in ["", "   ", LEGACY_UPDATE_URL, DEFAULT_UPDATE_URL] {
        assert!(normalize_update_url(url).is_empty());
    }
    let custom = "https://example.org/own-prices.json";
    assert_eq!(normalize_update_url(custom), custom);
    let old = format!("  {LEGACY_UPDATE_URL}  ");
    assert!(normalize_update_url(&old).is_empty());
}

#[test]
fn malformed_remote_prices_are_rejected_before_any_cache_write() {
    for bytes in [b"{".as_slice(), br#"{"models":{}}"#, br#"{"models":{"x":{"input":-1}}}"#] {
        assert!(parse_remote_table(bytes).is_err());
    }
    let parsed = parse_remote_table(DEFAULT_JSON.as_bytes()).unwrap();
    assert!(!parsed.models.is_empty());
    assert!(tables_eq(&parsed, &defaults()));
}

// ---------------------------------------------------------------------------
// 聚合：按日 / 按模型 / 按小时
// ---------------------------------------------------------------------------

/// 测试用：按默认（今天 + 昨天）小时聚合。
fn aggregate_and_price(rows: Vec<TokenRow>, table: &PricingTable) -> UsageAggregate {
    aggregate_and_price_for(rows, table, None)
}

fn row(model: &str, tokens: f64, ms: Option<i64>) -> TokenRow {
    TokenRow {
        model: model.to_string(),
        input: tokens,
        output: 0.0,
        cache_read: 0.0,
        cache_write: 0.0,
        actual_cents: 0.0,
        timestamp_ms: ms,
    }
}

fn ms(rfc3339: &str) -> i64 {
    DateTime::parse_from_rfc3339(rfc3339).unwrap().timestamp_millis()
}

#[test]
fn gpt_6_usage_keeps_family_cache_and_speed_prices() {
    let table = defaults();
    // 输入 10 万、输出 1 万、缓存读 10 万、缓存写 2 万；低于长上下文阈值。
    // 各型号按自己的价格折算，避免费用回退到裸 gpt-6 的 Astra 价。
    for (raw, expected_key, expected_usd) in [
        ("gpt-6-sol-high", "gpt-6-sol", 0.37),
        ("cursor-gpt-6-luna-max", "gpt-6-luna", 0.0185),
        ("gpt-6-1-sol-xhigh", "gpt-6.1-sol", 0.36),
        ("gpt-6-1-terra-xhigh", "gpt-6.1-terra", 0.18),
        ("gpt-6.2-astra-high", "gpt-6.2-astra", 1.44),
        ("gpt-6.3-astra", "gpt-6.3-astra", 1.44),
        ("cursor-gpt-6-2-sol-thinking-xhigh", "gpt-6.2-sol", 0.36),
        ("gpt-6-rosalind", "gpt-6-rosalind", 2.775),
        ("gpt-6-sol-high-fast", "gpt-6-sol-fast", 0.74),
        ("gpt-6-luna-max-fast", "gpt-6-luna-fast", 0.037),
        ("gpt-6_1-sol-high-fast", "gpt-6.1-sol-fast", 0.72),
        ("cursor-gpt-6_1-terra-high-fast", "gpt-6.1-terra-fast", 0.36),
        ("cursor-gpt-6_2-astra-xhigh-fast", "gpt-6.2-astra-fast", 2.88),
        ("gpt-6-3-astra-xhigh-fast", "gpt-6.3-astra-fast", 2.88),
        ("gpt-6.2-sol-high-fast", "gpt-6.2-sol-fast", 0.72),
        ("gpt-6-astra-ultrafast", "gpt-6-astra-ultrafast", 11.1),
        ("gpt-6.1-sol-ultrafast", "gpt-6.1-sol-ultrafast", 2.16),
        ("cursor-gpt-6_2-astra-xhigh-ultrafast", "gpt-6.2-astra-ultrafast", 4.32),
        ("gpt-6.2-sol-ultrafast-high", "gpt-6.2-sol-ultrafast", 1.08),
    ] {
        let usage = TokenRow {
            output: 10_000.0,
            cache_read: 100_000.0,
            cache_write: 20_000.0,
            ..row(raw, 100_000.0, None)
        };
        let (key, usd) = price_row(&usage, &table).unwrap();
        assert_eq!(key, expected_key, "{raw} 计价键不对");
        assert!((usd - expected_usd).abs() < 1e-12, "{raw} 单条费用不对：{usd}");

        let agg = aggregate_and_price(vec![usage], &table);
        assert_eq!(agg.models[0].model, expected_key, "{raw} 展示名不对");
        assert_eq!(agg.models[0].priced_as.as_deref(), Some(expected_key));
        assert_eq!(agg.unpriced_models, 0);
        assert!((agg.total_equivalent_usd - expected_usd).abs() < 1e-12,
            "{raw} 聚合费用不对：{}", agg.total_equivalent_usd);
    }
}

#[test]
fn new_price_variants_do_not_fall_back_to_family_prices() {
    let table = defaults();
    // 输入 1 万、输出 1 千、缓存读 5 千、缓存写 2 千，均处于收录的短上下文档。
    // 覆盖曾回退到基础款的子型号，以及 DeepSeek Flash 的共享价格和独立免费档。
    for (raw, expected_key, expected_usd) in [
        ("cursor-GPT-4-1-Nano-high", "gpt-4.1-nano", 0.001525),
        ("gemini-3-5-flash-lite-high", "gemini-3.5-flash-lite", 0.00565),
        ("gemini-3.1-flash-lite", "gemini-3.1-flash-lite", 0.004125),
        ("GLM-5-3-Flash-high", "glm-5.3-flash", 0.00215),
        ("glm-5_3-flashx-high", "glm-5.3-flashx", 0.005325),
        ("deepseek-flash", "deepseek-flash", 0.002115),
        ("deepseek-v4.1-flash-free", "deepseek-v4.1-flash-free", 0.0),
        ("claude-sonnet-5-5-thinking", "claude-sonnet-5.5", 0.0355),
        ("claude-5.5-haiku-high", "claude-haiku-5.5", 0.0018),
        ("minimax-m3.1-flash", "minimax-m3.1-flash", 0.002175),
    ] {
        let usage = TokenRow {
            output: 1_000.0,
            cache_read: 5_000.0,
            cache_write: 2_000.0,
            ..row(raw, 10_000.0, None)
        };
        let (key, usd) = price_row(&usage, &table).unwrap();
        assert_eq!(key, expected_key, "{raw} 计价键不对");
        assert!((usd - expected_usd).abs() < 1e-12, "{raw} 单条费用不对：{usd}");

        let agg = aggregate_and_price(vec![usage], &table);
        assert_eq!(agg.models[0].model, expected_key, "{raw} 展示名不对");
        assert_eq!(agg.models[0].priced_as.as_deref(), Some(expected_key));
        assert_eq!(agg.total_tokens, 18_000.0, "{raw} 应保留全部用量");
        assert_eq!(agg.unpriced_models, 0);
        assert!((agg.total_equivalent_usd - expected_usd).abs() < 1e-12,
            "{raw} 聚合费用不对：{}", agg.total_equivalent_usd);
    }
}

#[test]
fn deepseek_flash_versions_keep_separate_usage_with_shared_prices() {
    let table = defaults();
    let timestamp = ms("2026-11-11T12:00:00Z");
    let date = local_ymd_hour(timestamp).unwrap().0;
    let rows: Vec<_> = [
        "deepseek-flash", "deepseek-v4-flash", "deepseek-v4.1-flash",
        "cursor-DeepSeek-v4_1-flash-thinking", "deepseek-v5-flash",
    ].into_iter().map(|model| TokenRow {
        output: 1_000.0,
        cache_read: 5_000.0,
        cache_write: 2_000.0,
        ..row(model, 10_000.0, Some(timestamp))
    }).collect();
    for usage in &rows {
        let (key, usd) = price_row(usage, &table).unwrap();
        assert_eq!(key, "deepseek-flash");
        assert!((usd - 0.002115).abs() < 1e-12);
    }
    let agg = aggregate_and_price_for(rows, &table, Some(&[date]));
    assert_eq!(agg.models.len(), 4);
    assert_eq!(agg.unpriced_models, 0);
    for model in &agg.models {
        assert_eq!(model.priced_as.as_deref(), Some("deepseek-flash"));
        let events = if model.model == "deepseek-v4.1-flash" { 2 } else { 1 };
        assert_eq!(model.events, events);
        assert!((model.equivalent_usd - events as f64 * 0.002115).abs() < 1e-12);
    }
    assert!((agg.total_equivalent_usd - 5.0 * 0.002115).abs() < 1e-12);
    assert_eq!(agg.daily.len(), 1);
    assert_eq!(agg.daily[0].models.len(), 4);
    assert!((agg.daily[0].equivalent_usd - agg.total_equivalent_usd).abs() < 1e-12);
    assert_eq!(agg.hourly.len(), 1);
    assert!((agg.hourly[0].equivalent_usd - agg.total_equivalent_usd).abs() < 1e-12);
    for daily_model in &agg.daily[0].models {
        let model = agg.models.iter().find(|m| m.model == daily_model.model).unwrap();
        assert!((daily_model.equivalent_usd - model.equivalent_usd).abs() < 1e-12);
    }
}

#[test]
fn qwen_gemini_and_muse_usage_use_their_own_cache_and_tier_prices() {
    let table = defaults();
    // 短上下文：输入 1 万、输出 1 千、缓存读 5 千、缓存写 2 千。
    // 特别覆盖 Qwen 3.8 专属缓存价，以及 Muse Contributor 与 Standard 的价差。
    for (raw, expected_key, expected_usd) in [
        ("qwen3.8", "qwen3.8-max", 0.03185),
        ("cursor-qwen3-8-max-thinking", "qwen3.8-max", 0.03185),
        ("qwen3.8-flash", "qwen3.8-flash", 0.00245),
        // Preview 不支持缓存，不能沿用正式版的缓存读写价格。
        ("qwen3.7-max-preview", "qwen3.7-max-preview", 0.0325),
        ("qwen4-max-high", "qwen4-max", 0.023625),
        ("gemini-4-hydrogen-xhigh", "gemini-4-hydrogen", 0.022875),
        ("gemini-4-carbon", "gemini-4-carbon", 0.0305),
        ("muse-spark-1-3-contributor-high", "muse-spark-1.3-contributor", 0.00121),
        ("muse-spark-1.3", "muse-spark-1.3", 0.0175),
        ("muse-ember-1.0", "muse-ember-1.0", 0.00152),
    ] {
        let usage = TokenRow {
            output: 1_000.0,
            cache_read: 5_000.0,
            cache_write: 2_000.0,
            ..row(raw, 10_000.0, None)
        };
        let (key, usd) = price_row(&usage, &table).unwrap();
        assert_eq!(key, expected_key, "{raw}");
        assert!((usd - expected_usd).abs() < 1e-12, "{raw} 单条费用不对：{usd}");
        let agg = aggregate_and_price(vec![usage], &table);
        assert_eq!(agg.models[0].model, expected_key, "{raw}");
        assert_eq!(agg.models[0].priced_as.as_deref(), Some(expected_key));
        assert_eq!(agg.unpriced_models, 0);
        assert!((agg.total_equivalent_usd - expected_usd).abs() < 1e-12, "{raw}");
    }
}

#[test]
fn same_day_merges() {
    let table = defaults();
    let a = ms("2026-06-15T12:00:00Z");
    let b = ms("2026-06-15T13:00:00Z");
    let agg = aggregate_and_price(vec![row("gpt-5", 100.0, Some(a)), row("gpt-5", 50.0, Some(b))], &table);
    assert_eq!(agg.daily.len(), 1);
    assert_eq!(agg.daily[0].tokens, 150.0);
    assert_eq!(agg.total_tokens, 150.0);
}

#[test]
fn different_days_split() {
    let table = defaults();
    let a = ms("2026-06-15T12:00:00Z");
    let b = ms("2026-06-22T12:00:00Z");
    let agg = aggregate_and_price(vec![row("gpt-5", 100.0, Some(a)), row("gpt-5", 50.0, Some(b))], &table);
    assert_eq!(agg.daily.len(), 2);
    assert!(agg.daily[0].date < agg.daily[1].date);
    assert_eq!(agg.daily[0].tokens, 100.0);
    assert_eq!(agg.daily[1].tokens, 50.0);
}

#[test]
fn same_day_models_split() {
    let table = defaults();
    let a = ms("2026-06-15T12:00:00Z");
    let agg = aggregate_and_price(
        vec![
            row("gpt-5", 100.0, Some(a)),
            row("claude-4-sonnet", 40.0, Some(a)),
        ],
        &table,
    );
    assert_eq!(agg.daily.len(), 1);
    assert_eq!(agg.daily[0].models.len(), 2);
    assert_eq!(agg.daily[0].models[0].model, "gpt-5");
    assert_eq!(agg.daily[0].models[0].tokens, 100.0);
    assert_eq!(agg.daily[0].models[1].model, "claude-4-sonnet");
    assert_eq!(agg.daily[0].models[1].tokens, 40.0);
}

#[test]
fn effort_levels_merge_into_base_model() {
    let table = defaults();
    let a = ms("2026-06-15T12:00:00Z");
    let agg = aggregate_and_price(
        vec![
            row("claude-4.5-sonnet-thinking", 100.0, Some(a)),
            row("claude-4.5-sonnet", 50.0, Some(a)),
        ],
        &table,
    );
    assert_eq!(agg.models.len(), 1);
    assert_eq!(agg.models[0].model, "claude-4.5-sonnet");
    assert_eq!(agg.models[0].total_tokens, 150.0);
    assert_eq!(agg.daily.len(), 1);
    assert_eq!(agg.daily[0].models.len(), 1);
    assert_eq!(agg.daily[0].models[0].tokens, 150.0);
}

#[test]
fn missing_timestamp_excluded_from_daily() {
    let table = defaults();
    let a = ms("2026-06-15T12:00:00Z");
    let agg = aggregate_and_price(vec![row("gpt-5", 100.0, Some(a)), row("gpt-5", 50.0, None)], &table);
    assert_eq!(agg.daily.len(), 1);
    assert_eq!(agg.daily[0].tokens, 100.0);
    assert_eq!(agg.total_tokens, 150.0);
}

#[test]
fn hourly_buckets_only_for_today_and_yesterday() {
    use chrono::Timelike;
    let table = defaults();
    let now = Local::now();
    let now_ms = now.timestamp_millis();
    // 昨天同一时刻：按日历日回退，取该日中午避开夏令时切换的边界小时
    let yesterday_noon = now
        .date_naive()
        .pred_opt()
        .unwrap()
        .and_hms_opt(12, 0, 0)
        .unwrap()
        .and_local_timezone(Local)
        .single()
        .unwrap();
    let yesterday_ms = yesterday_noon.timestamp_millis();
    let old = ms("2026-06-15T12:00:00Z");
    let agg = aggregate_and_price(
        vec![
            row("gpt-5", 100.0, Some(now_ms)),
            row("gpt-5", 30.0, Some(yesterday_ms)),
            row("gpt-5", 50.0, Some(old)),
        ],
        &table,
    );
    // 今天与昨天的行进入 hourly（日期升序：昨天在前），更早的日期不进入
    assert_eq!(agg.hourly.len(), 2);
    let y = &agg.hourly[0];
    assert_eq!(y.date, yesterday_noon.format("%Y-%m-%d").to_string());
    assert_eq!(y.hour, 12);
    assert_eq!(y.tokens, 30.0);
    let h = &agg.hourly[1];
    assert_eq!(h.date, now.format("%Y-%m-%d").to_string());
    assert_eq!(h.hour, now.hour());
    assert_eq!(h.tokens, 100.0);
}

// ---------------------------------------------------------------------------
// 价格表分层：内置默认 → 在线更新 → 用户改价
// ---------------------------------------------------------------------------

fn price(input: f64, output: f64) -> ModelPrice {
    ModelPrice {
        input,
        output,
        cache_read: 0.0,
        cache_write: 0.0,
    }
}

fn table(note: Option<&str>, models: &[(&str, ModelPrice)]) -> PricingTable {
    PricingTable {
        note: note.map(str::to_string),
        models: models
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
    }
}

fn entry(key: &str, p: &ModelPrice) -> PricingEntry {
    PricingEntry {
        key: key.to_string(),
        input: p.input,
        output: p.output,
        cache_read: p.cache_read,
        cache_write: p.cache_write,
        source: String::new(),
    }
}

#[test]
fn deepseek_flash_legacy_alias_prices_are_ignored_in_all_layers() {
    let legacy = table(None, &[
        ("deepseek-v4-flash", price(99.0, 99.0)),
        ("deepseek-v4.1-flash", price(88.0, 88.0)),
        ("cursor-deepseek-v4_1-flash-high", price(77.0, 77.0)),
    ]);
    // 只有旧别名变化不会产生有效价格变化，也不修改输入缓存。
    let original = legacy.clone();
    assert!(tables_eq(&base_of(legacy.clone()), &defaults()));
    assert!(tables_eq(&legacy, &original));

    let mut remote = legacy.clone();
    remote.models.insert("deepseek-flash".into(), price(2.0, 3.0));
    let mut effective = base_of(remote);
    let custom = ModelPrice { input: 1.0, output: 2.0, cache_read: 3.0, cache_write: 4.0 };
    for expected in [price(2.0, 3.0), custom.clone()] {
        assert_eq!(effective.models.len(), defaults().models.len());
        for model in ["deepseek-flash", "deepseek-v4-flash", "deepseek-v4.1-flash", "deepseek-v5-flash"] {
            let (key, actual) = crate::model_match::resolve(&effective, model).unwrap();
            assert_eq!(key, "deepseek-flash");
            assert!(price_eq(actual, &expected));
        }
        let mut user = legacy.clone();
        user.models.insert("deepseek-flash".into(), custom.clone());
        overlay(&mut effective, user);
    }
    let (_, usd) = price_row(&TokenRow {
        output: 1_000.0, cache_read: 5_000.0, cache_write: 2_000.0,
        ..row("deepseek-v4.1-flash", 10_000.0, None)
    }, &effective).unwrap();
    assert!((usd - 0.035).abs() < 1e-12);
    assert!(tables_eq(&legacy, &original));
}

#[test]
fn deepseek_flash_aliases_cannot_be_saved_as_separate_prices() {
    let base = defaults();
    for model in [
        "deepseek-v4-flash", "deepseek-v4.1-flash", "cursor-DeepSeek-v4_1-flash-thinking",
        "deepseek-v5-flash-fast", "deepseek-flash-latest",
    ] {
        let err = diff_overrides(&base, &[entry(model, &price(9.0, 9.0))]).unwrap_err();
        assert_eq!(err, "pricing_shared_flash_rate");
    }
    let overrides = diff_overrides(&base, &[entry("deepseek-flash", &price(9.0, 9.0))]).unwrap();
    assert_eq!(overrides.len(), 1);
    assert!(price_eq(&overrides["deepseek-flash"], &price(9.0, 9.0)));
}

#[test]
fn remote_layer_overrides_defaults_and_adds_models() {
    let d = defaults();
    let remote = table(
        Some("远端说明"),
        &[("gpt-5", price(9.0, 90.0)), ("brand-new", price(1.0, 2.0))],
    );
    let base = base_of(remote);
    assert_eq!(base.note.as_deref(), Some("远端说明"));
    assert!(price_eq(base.models.get("gpt-5").unwrap(), &price(9.0, 90.0)));
    assert!(base.models.contains_key("brand-new"));
    // 未覆盖的模型保持默认价，总数 = 默认 + 新增
    assert!(price_eq(
        base.models.get("gpt-4o").unwrap(),
        d.models.get("gpt-4o").unwrap()
    ));
    assert_eq!(base.models.len(), d.models.len() + 1);
}

#[test]
fn base_of_empty_equals_defaults() {
    assert!(tables_eq(&base_of(PricingTable::default()), &defaults()));
}

#[test]
fn remote_keys_lowercased() {
    let base = base_of(table(None, &[("GPT-5", price(9.0, 90.0))]));
    assert!(price_eq(base.models.get("gpt-5").unwrap(), &price(9.0, 90.0)));
}

#[test]
fn diff_overrides_keeps_only_changes() {
    let base = base_of(table(None, &[("remote-model", price(9.0, 90.0))]));
    let unchanged = base.models.get("gpt-5").unwrap().clone();
    let entries = vec![
        entry("gpt-5", &unchanged),               // 与默认一致 → 丢弃
        entry("remote-model", &price(9.0, 90.0)), // 与在线层一致 → 丢弃
        entry("my-custom", &price(1.0, 2.0)),     // 基础层没有 → 保留
        entry("  GPT-5 ", &price(0.5, 0.5)),      // 改价（键归一化）→ 保留
    ];
    let overrides = diff_overrides(&base, &entries).unwrap();
    assert_eq!(overrides.len(), 2);
    assert!(overrides.contains_key("my-custom"));
    assert!(price_eq(overrides.get("gpt-5").unwrap(), &price(0.5, 0.5)));
}

#[test]
fn diff_overrides_rejects_invalid_numbers() {
    let bad = ModelPrice {
        input: f64::NAN,
        ..ModelPrice::default()
    };
    assert!(diff_overrides(&defaults(), &[entry("x", &bad)]).is_err());
    let neg = ModelPrice {
        output: -1.0,
        ..ModelPrice::default()
    };
    assert!(diff_overrides(&defaults(), &[entry("y", &neg)]).is_err());
}

#[test]
fn update_check_equality_semantics() {
    // 远端内容与内置默认一致 → 视为无更新
    assert!(tables_eq(&base_of(defaults()), &base_of(PricingTable::default())));
    // 远端改价 → 有更新；应用（缓存同表）后再查 → 无更新
    let mut fetched = defaults();
    fetched.models.insert("gpt-5".into(), price(9.0, 90.0));
    assert!(!tables_eq(&base_of(fetched.clone()), &base_of(PricingTable::default())));
    assert!(tables_eq(&base_of(fetched.clone()), &base_of(fetched)));
}
