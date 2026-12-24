//! OpenCode 请求明细分段同步。分段只影响请求顺序，整个区间共用一次完成事务。
use super::{complete_range, needs_timing_backfill, parse_event, save_page, watermark, Connection, DAY};
use rusqlite::{params, OptionalExtension};
use serde_json::Value;
use std::{collections::HashSet, future::Future};
use tokio::sync::{Mutex, Semaphore};

const HOUR: i64 = DAY / 24;
const RECENT_OVERLAP: i64 = HOUR / 2;
const REPLAY_INTERVAL: i64 = 6 * HOUR;
const REPLAY_OVERLAP: i64 = 2 * DAY;
const RETENTION: i64 = 30 * DAY;
// Console 的 request-logs 实测接受 100，101 即返回 HTTP 400。
const PAGE_SIZE: i64 = 100;
// 所有窗口、工作区合计至多四个明细请求，避免总览并发倍增。
const CONCURRENCY: usize = 4;
static REQUESTS: Semaphore = Semaphore::const_new(CONCURRENCY);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Sweep {
    Recent,
    Replay,
    Full,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Plan {
    pub since: i64,
    pub until: i64,
    pub sweep: Sweep,
}

pub(super) fn plan(db: &Connection, workspace: &str, until: i64, full: bool) -> Result<Plan, String> {
    let oldest = until - RETENTION;
    let all = Plan {
        since: oldest,
        until,
        sweep: Sweep::Full,
    };
    if full || needs_timing_backfill(db, workspace)? {
        return Ok(all);
    }
    let last = watermark(db, workspace)?;
    let previous = db
        .query_row(
            "SELECT replay_ms,full_ms FROM sync_sweeps WHERE workspace=?1",
            [workspace],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()
        .map_err(|_| "opencode_archive_read_failed")?;
    // 首次、旧库、备份恢复与时钟回拨都先校验整个可查区间。
    let Some((replayed, checked)) = previous else {
        return Ok(all);
    };
    if checked <= 0 || checked > replayed || replayed > last || last > until || until - checked >= DAY {
        return Ok(all);
    }
    let (since, sweep) = if until - replayed >= REPLAY_INTERVAL {
        // 从上次补查的截止点往前重叠，期间多次短增量不能把补查起点推走。
        (replayed - REPLAY_OVERLAP, Sweep::Replay)
    } else {
        (last - RECENT_OVERLAP, Sweep::Recent)
    };
    Ok(Plan {
        since: since.max(oldest),
        until,
        sweep,
    })
}

pub(super) fn completed(
    db: &mut Connection,
    workspace: &str,
    start: i64,
    end: i64,
    sweep: Sweep,
) -> Result<(), String> {
    let tx = db.transaction().map_err(|_| "opencode_archive_write_failed")?;
    complete_range(&tx, workspace, start, end)?;
    match sweep {
        Sweep::Full => {
            tx.execute(
                "INSERT OR IGNORE INTO timing_backfill(workspace) VALUES(?1)",
                [workspace],
            )
            .map_err(|_| "opencode_archive_write_failed")?;
            tx.execute(
                "INSERT INTO sync_sweeps VALUES(?1,?2,?2) ON CONFLICT(workspace)
                        DO UPDATE SET replay_ms=excluded.replay_ms,full_ms=excluded.full_ms",
                params![workspace, end],
            )
            .map_err(|_| "opencode_archive_write_failed")?;
        }
        Sweep::Replay => {
            tx.execute(
                "UPDATE sync_sweeps SET replay_ms=?2 WHERE workspace=?1",
                params![workspace, end],
            )
            .map_err(|_| "opencode_archive_write_failed")?;
        }
        Sweep::Recent => {}
    }
    tx.commit().map_err(|_| "opencode_archive_write_failed".into())
}

/// 归档仅用于估算负载。无论本机是否缺记录，分段的并集都覆盖整个请求区间。
fn windows(db: &Connection, workspace: &str, plan: Plan) -> Result<Vec<(i64, i64)>, String> {
    let Plan { since, until, .. } = plan;
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM events WHERE workspace=?1 AND time BETWEEN ?2 AND ?3",
            params![workspace, since, until],
            |r| r.get(0),
        )
        .map_err(|_| "opencode_archive_read_failed")?;
    let mut edges = vec![since];
    if count >= 2 * PAGE_SIZE {
        // 用时间索引取分位点，避免高频使用集中在某一天、某一段独占全部页。
        let parts = (count / PAGE_SIZE).min(CONCURRENCY as i64);
        let mut cut = db
            .prepare(
                "SELECT time FROM events WHERE workspace=?1 AND time BETWEEN ?2 AND ?3
                 ORDER BY time LIMIT 1 OFFSET ?4",
            )
            .map_err(|_| "opencode_archive_read_failed")?;
        for i in 1..parts {
            let time: i64 = cut
                .query_row(params![workspace, since, until, count * i / parts], |r| r.get(0))
                .map_err(|_| "opencode_archive_read_failed")?;
            if time > *edges.last().unwrap() && time < until {
                edges.push(time);
            }
        }
    } else if count == 0 && until - since >= REPLAY_OVERLAP && watermark(db, workspace)? < since {
        // 首次同步没有分布信息，远期按周、近两天每六小时一段，由空闲任务继续领取。
        let recent = until - REPLAY_OVERLAP;
        let weeks = (recent - since) / (7 * DAY);
        for i in (0..=weeks).rev() {
            let edge = recent - i * 7 * DAY;
            if edge > since {
                edges.push(edge);
            }
        }
        edges.extend((recent + REPLAY_INTERVAL..until).step_by(REPLAY_INTERVAL as usize));
    }
    edges.push(until);
    // since 与 until 均含端点。相邻段共享一毫秒，靠工作区和记录 ID 消除重复。
    Ok(edges.windows(2).map(|pair| (pair[0], pair[1])).collect())
}

struct Batch<'a, F> {
    db: &'a mut Connection,
    fetch: F,
    remaining: Vec<(i64, i64)>,
    start: i64,
    end: i64,
}

pub(super) async fn sync_pages<F, Fut>(
    db: &mut Connection,
    workspace: &str,
    plan: Plan,
    fetch: F,
) -> Result<(), String>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<Value, String>>,
{
    let remaining = windows(db, workspace, plan)?;
    let batch = Mutex::new(Batch {
        db,
        fetch,
        remaining,
        start: plan.since,
        end: plan.until,
    });
    // 同一任务内并发等待网络，短暂借用同一条 SQLite 连接写入。出错即取消其他分段。
    let worker = || async {
        loop {
            let next = batch.lock().await.remaining.pop();
            let Some((since, until)) = next else {
                return Ok::<(), String>(());
            };
            download(&batch, workspace, plan.until, since, until).await?;
        }
    };
    tokio::try_join!(worker(), worker(), worker(), worker())?;
    let batch = batch.into_inner();
    if batch.start >= batch.end {
        return Err("opencode_invalid_response".into());
    }
    completed(batch.db, workspace, batch.start, batch.end, plan.sweep)
}

async fn download<F, Fut>(
    batch: &Mutex<Batch<'_, F>>,
    workspace: &str,
    cutoff: i64,
    since: i64,
    until: i64,
) -> Result<(), String>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<Value, String>>,
{
    let mut bound = until;
    let mut cursor = String::new();
    let mut seen = HashSet::new();
    let mut restarted = false;
    loop {
        let mut url = reqwest::Url::parse("https://opencode.ai/console/api/request-logs").unwrap();
        url.query_pairs_mut()
            .append_pair("category", "inference")
            .append_pair("since", &since.to_string())
            .append_pair("until", &bound.to_string())
            .append_pair("limit", &PAGE_SIZE.to_string());
        if !cursor.is_empty() {
            url.query_pairs_mut().append_pair("cursor", &cursor);
        }
        let result = {
            let _permit = REQUESTS.acquire().await.map_err(|_| "opencode_network_error")?;
            let request =
                (batch.lock().await.fetch)(format!("/api/request-logs?{}", url.query().unwrap()));
            request.await
        };
        let body = match result {
            Err(e) if e == "opencode_http_409" && !restarted => {
                restarted = true;
                cursor.clear();
                seen.clear();
                continue;
            }
            other => other?,
        };
        let items = body["items"].as_array().ok_or("opencode_invalid_response")?;
        let response_until = body["until"]
            .as_i64()
            .filter(|n| *n > since && *n <= until)
            .ok_or("opencode_invalid_response")?;
        // 仅最右段的第一页允许服务端收窄上界。内部段缩短会留下缺口，不能标记完成。
        if cursor.is_empty() && !restarted && until == cutoff {
            bound = response_until;
        } else if response_until != bound {
            return Err("opencode_cursor_changed".into());
        }
        let mut rows = Vec::new();
        for item in items {
            if let Some(row) = parse_event(item, workspace)? {
                if row.time >= since && row.time <= bound {
                    rows.push(row);
                }
            }
        }
        {
            let mut batch = batch.lock().await;
            if let Some(days) = body.get("retentionDays") {
                let days = days
                    .as_i64()
                    .filter(|d| *d > 0 && *d <= 365)
                    .ok_or("opencode_invalid_response")?;
                // 保留期相对于整轮截止点计算，不能按各历史分段的终点向前推。
                batch.start = batch.start.max(cutoff - days * DAY);
            }
            if until == cutoff {
                batch.end = bound;
            }
            save_page(batch.db, workspace, &rows)?;
        }
        match body.get("nextCursor") {
            Some(Value::Null) => return Ok(()),
            Some(Value::String(next)) if !next.is_empty() && seen.insert(next.clone()) => {
                cursor = next.clone()
            }
            _ => return Err("opencode_invalid_cursor".into()),
        }
    }
}
