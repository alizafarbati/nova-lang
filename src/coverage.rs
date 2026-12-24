//! Line coverage and profiling counters for the Nova VM.
//!
//! The VM counts how many times each instruction executes into a plain
//! `Vec<u32>` per chunk (no locks on the hot path) and merges those counters
//! into this module's global store when the run ends. Counting is armed by
//! [`enable`] and checked once per run, so a disabled VM pays a single
//! predictable branch per instruction - the same cost as the op counter.
//!
//! Consumers:
//!   * `nova run --coverage <file>` - per-line table + summary for one run.
//!   * `nova profile <file>` - hottest lines of one run.
//!   * `nova test --coverage` - per-file summaries across a test suite.
//!
//! The store is process-global and Mutex-backed: call [`reset`] between runs
//! that must be measured independently.

use crate::bytecode::Chunk;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Mutex;

thread_local! {
    /// Whether coverage counting is armed on this thread. Thread-local so a
    /// parallel test thread or a `thread_run` child never counts into (or
    /// pollutes) another thread's run.
    static ENABLED: Cell<bool> = const { Cell::new(false) };
}

/// One chunk's accumulated counts. Entries are keyed by chunk name plus the
/// exact line table, so a chunk re-run merges into its own entry while two
/// different chunks that happen to share a name stay separate.
struct ChunkEntry {
    name: String,
    lines: Vec<u32>,
    counts: Vec<u32>,
}

static STORE: Mutex<Vec<ChunkEntry>> = Mutex::new(Vec::new());

fn lock_store() -> std::sync::MutexGuard<'static, Vec<ChunkEntry>> {
    STORE.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// Control API
// ---------------------------------------------------------------------------

/// Arm coverage counting: the next VM runs record per-instruction counts.
pub fn enable() {
    ENABLED.with(|enabled| enabled.set(true));
}

/// Disarm coverage counting. Counters already collected stay in the store
/// until [`reset`].
pub fn disable() {
    ENABLED.with(|enabled| enabled.set(false));
}

/// Whether counting is currently armed.
pub fn is_enabled() -> bool {
    ENABLED.with(|enabled| enabled.get())
}

/// Drop everything collected so far.
pub fn reset() {
    lock_store().clear();
}

/// Aggregated execution counts: one `(chunk_name, line, count)` per distinct
/// source line of every chunk in the store, sorted by chunk name then line.
/// Lines that never executed appear with `count == 0`.
pub fn report() -> Vec<(String, u32, u32)> {
    let store = lock_store();
    let mut agg: BTreeMap<(String, u32), u32> = BTreeMap::new();
    for e in store.iter() {
        // Sum instruction counts per line within this chunk first, then fold
        // into the global map (avoids cloning the name per instruction).
        let mut per_line: BTreeMap<u32, u32> = BTreeMap::new();
        for (ip, &line) in e.lines.iter().enumerate() {
            let c = e.counts.get(ip).copied().unwrap_or(0);
            let slot = per_line.entry(line).or_insert(0);
            *slot = slot.saturating_add(c);
        }
        for (line, c) in per_line {
            let slot = agg.entry((e.name.clone(), line)).or_insert(0);
            *slot = slot.saturating_add(c);
        }
    }
    agg.into_iter().map(|((n, l), c)| (n, l, c)).collect()
}

/// `(covered, total)` over the aggregated report: total is the number of
/// distinct `(chunk, line)` pairs, covered those with at least one execution.
pub fn summary() -> (usize, usize) {
    let rep = report();
    let covered = rep.iter().filter(|e| e.2 > 0).count();
    (covered, rep.len())
}

/// Line coverage as a percentage. An empty report scores `0.0`, not 100.
pub fn pct(covered: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        covered as f64 * 100.0 / total as f64
    }
}

/// `covered X/Y lines (Z%)` for the current store - shared by every frontend.
pub fn summary_text() -> String {
    let (c, t) = summary();
    format!("covered {}/{} lines ({:.1}%)", c, t, pct(c, t))
}

/// Per-line totals for one chunk: `(line, count)` for every distinct line in
/// `lines`, sorted by line, with counts summed across instructions and across
/// chunk entries sharing that name.
pub fn line_counts(chunk_name: &str, lines: &[u32]) -> Vec<(u32, u32)> {
    let mut map: BTreeMap<u32, u32> = BTreeMap::new();
    for l in lines {
        map.entry(*l).or_insert(0);
    }
    for (name, line, count) in report() {
        if name == chunk_name {
            if let Some(slot) = map.get_mut(&line) {
                *slot = slot.saturating_add(count);
            }
        }
    }
    map.into_iter().collect()
}

/// The `nova run --coverage` per-line table for one chunk: `line NNN: count`
/// for executed lines, `line NNN: -` for lines carrying instructions that
/// never ran.
pub fn render_line_table(chunk_name: &str, lines: &[u32]) -> String {
    let mut out = String::new();
    for (line, count) in line_counts(chunk_name, lines) {
        if count > 0 {
            out.push_str(&format!("line {}: {}\n", line, count));
        } else {
            out.push_str(&format!("line {}: -\n", line));
        }
    }
    out
}

/// The `nova profile` table: the `limit` hottest executed lines as
/// `NNN  count  source text` (`source` is the original file, when known),
/// followed by the total instruction count.
pub fn render_profile(limit: usize, source: Option<&str>, ops: u64) -> String {
    let mut rows: Vec<(String, u32, u32)> = report().into_iter().filter(|e| e.2 > 0).collect();
    // Hottest first; ties ordered by chunk name then line for stable output.
    rows.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)).then_with(|| a.1.cmp(&b.1)));

    let src_lines: Vec<&str> = source.map(|s| s.lines().collect()).unwrap_or_default();
    let mut out = String::new();
    for (_, line, count) in rows.iter().take(limit) {
        let text = src_lines
            .get((*line as usize).saturating_sub(1))
            .map(|t| t.trim_end())
            .unwrap_or("");
        if text.is_empty() {
            out.push_str(&format!("{:>4}  {:>9}\n", line, count));
        } else {
            out.push_str(&format!("{:>4}  {:>9}  {}\n", line, count, text));
        }
    }
    out.push_str(&format!("total ops: {}\n", ops));
    out
}

// ---------------------------------------------------------------------------
// VM plumbing
// ---------------------------------------------------------------------------

/// Per-run counters handed to the interpreter loop. Constructed once per run;
/// when coverage is disabled it holds nothing and does no work, and on drop
/// (every exit path, errors included) it merges its counters into the store.
pub struct RunCounters<'a> {
    chunks: &'a [Chunk],
    counts: Vec<Vec<u32>>,
    active: bool,
}

impl<'a> RunCounters<'a> {
    /// Allocate one counter row per chunk (sized to its code) when armed.
    pub fn new(chunks: &'a [Chunk]) -> Self {
        let active = is_enabled();
        let counts = if active {
            chunks.iter().map(|c| vec![0u32; c.code.len()]).collect()
        } else {
            Vec::new()
        };
        RunCounters {
            chunks,
            counts,
            active,
        }
    }

    /// A permanently inactive guard: nothing is allocated, nothing merges.
    /// Used by the coverage-free monomorphisation of the interpreter loop.
    pub fn inactive(chunks: &'a [Chunk]) -> Self {
        RunCounters {
            chunks,
            counts: Vec::new(),
            active: false,
        }
    }

    /// Record one executed instruction. Only called when active.
    #[inline(always)]
    pub fn hit(&mut self, chunk: usize, ip: usize) {
        let c = &mut self.counts[chunk][ip];
        *c = c.saturating_add(1);
    }
}

impl Drop for RunCounters<'_> {
    fn drop(&mut self) {
        if self.active {
            merge(self.chunks, &self.counts);
        }
    }
}

/// Fold one run's counters into the global store, merging with an existing
/// entry when the chunk name and line table match exactly.
fn merge(chunks: &[Chunk], counts: &[Vec<u32>]) {
    let mut store = lock_store();
    for (ch, cnts) in chunks.iter().zip(counts.iter()) {
        match store
            .iter_mut()
            .find(|e| e.name == ch.name && e.lines == ch.lines)
        {
            Some(e) => {
                for (dst, src) in e.counts.iter_mut().zip(cnts.iter()) {
                    *dst = dst.saturating_add(*src);
                }
            }
            None => store.push(ChunkEntry {
                name: ch.name.clone(),
                lines: ch.lines.clone(),
                counts: cnts.clone(),
            }),
        }
    }
}

/// Serialises tests that touch the process-global store (coverage.rs and
/// testrunner.rs tests share it through this one lock).
#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::Op;

    /// A synthetic chunk with one instruction per line in `lines`.
    fn chunk(name: &str, lines: &[u32]) -> Chunk {
        Chunk {
            name: name.to_string(),
            arity: 0,
            nlocals: 0,
            code: vec![Op::Nil; lines.len()],
            consts: Vec::new(),
            lines: lines.to_vec(),
        }
    }

    #[test]
    fn enable_disable_toggle() {
        let _g = test_lock();
        disable();
        assert!(!is_enabled());
        enable();
        assert!(is_enabled());
        disable();
        assert!(!is_enabled());
    }

    #[test]
    fn counters_merge_and_report_per_line() {
        let _g = test_lock();
        reset();
        // Two instructions on line 3, one on line 4: counts sum per line.
        let ch = chunk("cov_test_merge", &[3, 3, 4]);
        merge(std::slice::from_ref(&ch), &[vec![2, 5, 1]]);
        // A second run of the same chunk merges into the same entry.
        merge(std::slice::from_ref(&ch), &[vec![1, 0, 0]]);

        let rep = report();
        let mine: Vec<(u32, u32)> = rep
            .iter()
            .filter(|e| e.0 == "cov_test_merge")
            .map(|e| (e.1, e.2))
            .collect();
        assert_eq!(mine, vec![(3, 8), (4, 1)]);

        let table = render_line_table("cov_test_merge", &ch.lines);
        assert_eq!(table, "line 3: 8\nline 4: 1\n");

        reset();
        assert!(report().iter().all(|e| e.0 != "cov_test_merge"));
    }

    #[test]
    fn never_executed_lines_render_as_dash() {
        let _g = test_lock();
        reset();
        let ch = chunk("cov_test_never", &[10, 10, 11, 12]);
        merge(std::slice::from_ref(&ch), &[vec![1, 0, 0, 7]]);
        assert_eq!(
            render_line_table("cov_test_never", &ch.lines),
            "line 10: 1\nline 11: -\nline 12: 7\n"
        );
        reset();
    }

    #[test]
    fn distinct_chunks_with_same_name_stay_separate() {
        let _g = test_lock();
        reset();
        // Same name, different line tables: two entries, counts not conflated.
        let a = chunk("cov_test_dup", &[1]);
        let b = chunk("cov_test_dup", &[2]);
        merge(&[a, b], &[vec![3], vec![9]]);
        let rep = report();
        let mine: Vec<(u32, u32)> = rep
            .iter()
            .filter(|e| e.0 == "cov_test_dup")
            .map(|e| (e.1, e.2))
            .collect();
        assert_eq!(mine, vec![(1, 3), (2, 9)]);
        reset();
    }

    #[test]
    fn summary_and_pct() {
        let _g = test_lock();
        reset();
        let ch = chunk("cov_test_summary", &[1, 2, 3, 4]);
        merge(std::slice::from_ref(&ch), &[vec![1, 0, 2, 0]]);
        let (c, t) = summary();
        assert_eq!((c, t), (2, 4));
        assert_eq!(pct(c, t), 50.0);
        assert_eq!(summary_text(), "covered 2/4 lines (50.0%)");
        assert_eq!(pct(0, 0), 0.0);
        reset();
    }

    #[test]
    fn profile_ranks_hottest_and_shows_source() {
        let _g = test_lock();
        reset();
        let src = "let a = 1;\nlet b = 2;\nlet c = a + b;\n";
        let ch = chunk("cov_test_profile", &[1, 2, 2, 3]);
        merge(std::slice::from_ref(&ch), &[vec![1, 5, 5, 2]]);
        let out = render_profile(2, Some(src), 13);
        // Line 2 wins the tie with line 3 on count; source text is attached.
        assert_eq!(
            out,
            "   2         10  let b = 2;\n   3          2  let c = a + b;\ntotal ops: 13\n"
        );
        assert!(render_profile(20, None, 13).ends_with("total ops: 13\n"));
        reset();
    }

    #[test]
    fn vm_run_records_counts_when_enabled() {
        let _g = test_lock();
        reset();
        let src = "let x = 1;\nlet y = 2;\nprint(x + y);\n";
        let tokens = crate::lexer::lex(src).expect("lex");
        let stmts = crate::parser::parse_program(tokens).expect("parse");
        let program = crate::compiler::compile(&stmts).expect("compile");

        enable();
        let mut machine = super::super::VM::new();
        machine.set_output_capture(true);
        machine.run_program(&program).expect("run");
        disable();
        machine.take_output();

        let rep = report();
        let main: Vec<&(String, u32, u32)> =
            rep.iter().filter(|e| e.0 == program.chunks[0].name).collect();
        assert!(!main.is_empty(), "main chunk must be recorded");
        assert!(main.iter().all(|e| e.2 > 0), "every main line executed here");
        let (c, t) = summary();
        assert!(c > 0 && t >= c);
        reset();
    }
}
