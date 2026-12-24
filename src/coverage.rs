//! Line and branch coverage plus profiling counters for the Nova VM.
//!
//! The VM counts how many times each instruction executes into a plain
//! `Vec<u32>` per chunk (no locks on the hot path) and merges those counters
//! into this module's global store when the run ends. Counting is armed by
//! [`enable`] and checked once per run, so a disabled VM pays a single
//! predictable branch per instruction - the same cost as the op counter.
//!
//! Branch coverage follows the same pattern: every conditional jump
//! (`JumpIfFalse` / `JumpIfTrue`) in the compiled chunk is a branch site,
//! keyed by its bytecode IP plus target. The VM records which outcome fired
//! (jump taken vs fall-through), so the site identity lives in the bytecode
//! itself and survives optimizer passes: a branch the optimizer folds away
//! simply no longer exists in the final code. `if`/`elif`/`else`, match arm
//! tests and short-circuit `&&`/`||` all compile to these conditional jumps,
//! and two arms sharing a source line still have distinct IPs. Both
//! counters are compiled out of the non-coverage monomorphisation of the
//! interpreter loop.
//!
//! Consumers:
//!   * `nova run --coverage <file>` - per-line table + line/branch summary.
//!   * `nova profile <file>` - hottest lines of one run.
//!   * `nova test --coverage` - per-file summaries across a test suite.
//!
//! The store is process-global and Mutex-backed: call [`reset`] between runs
//! that must be measured independently.

use crate::bytecode::{Chunk, Op};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Mutex;

thread_local! {
    /// Whether coverage counting is armed on this thread. Thread-local so a
    /// parallel test thread or a `thread_run` child never counts into (or
    /// pollutes) another thread's run.
    static ENABLED: Cell<bool> = const { Cell::new(false) };
}

/// One conditional-jump site's accumulated counters inside a chunk entry.
#[derive(Clone, Debug)]
struct BranchEntry {
    ip: u32,
    target: u32,
    line: u32,
    taken: u32,
    not_taken: u32,
}

/// One chunk's accumulated counts. Entries are keyed by chunk name plus the
/// exact line table (and branch-site layout), so a chunk re-run merges into
/// its own entry while two different chunks that happen to share a name stay
/// separate.
struct ChunkEntry {
    name: String,
    lines: Vec<u32>,
    counts: Vec<u32>,
    /// One entry per conditional jump in `code`, in IP order.
    branches: Vec<BranchEntry>,
}

/// A branch site from the accumulated store, exposed by [`branch_report`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchInfo {
    pub chunk: String,
    /// Bytecode index of the `JumpIfFalse` / `JumpIfTrue`.
    pub ip: u32,
    /// Jump target for the taken outcome.
    pub target: u32,
    pub line: u32,
    /// Times the jump was taken (branch to `target`).
    pub taken: u32,
    /// Times the condition fell through to the next instruction.
    pub not_taken: u32,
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

/// Every conditional-jump site in the store, sorted by chunk, IP and target.
/// Each site carries both outcomes: `taken` (jumped to `target`) and
/// `not_taken` (fell through). Sites are keyed by their compiled bytecode
/// IP, so two branches on the same source line (e.g. two match arms) stay
/// distinct.
pub fn branch_report() -> Vec<BranchInfo> {
    let store = lock_store();
    let mut rows: Vec<BranchInfo> = Vec::new();
    for e in store.iter() {
        for b in &e.branches {
            rows.push(BranchInfo {
                chunk: e.name.clone(),
                ip: b.ip,
                target: b.target,
                line: b.line,
                taken: b.taken,
                not_taken: b.not_taken,
            });
        }
    }
    rows.sort_by(|a, b| {
        a.chunk
            .cmp(&b.chunk)
            .then_with(|| a.ip.cmp(&b.ip))
            .then_with(|| a.target.cmp(&b.target))
            .then_with(|| a.line.cmp(&b.line))
    });
    rows
}

/// `(covered, total)` over the branch report. Every branch site has two
/// outcomes (taken and not-taken), so `total` is twice the site count and
/// `covered` is the number of outcomes that fired at least once.
pub fn branch_summary() -> (usize, usize) {
    let rep = branch_report();
    let mut covered = 0usize;
    for b in &rep {
        if b.taken > 0 {
            covered += 1;
        }
        if b.not_taken > 0 {
            covered += 1;
        }
    }
    (covered, rep.len() * 2)
}

/// `branches covered X/Y (Z%)` for the current store.
pub fn branch_summary_text() -> String {
    let (c, t) = branch_summary();
    format!("branches covered {}/{} ({:.1}%)", c, t, pct(c, t))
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
    /// Per-instruction branch outcome counters, parallel to `counts` and
    /// indexed by the conditional jump's own IP. Only read at jump sites.
    taken: Vec<Vec<u32>>,
    not_taken: Vec<Vec<u32>>,
    active: bool,
}

impl<'a> RunCounters<'a> {
    /// Allocate one counter row per chunk (sized to its code) when armed.
    pub fn new(chunks: &'a [Chunk]) -> Self {
        let active = is_enabled();
        let (counts, taken, not_taken) = if active {
            let counts: Vec<Vec<u32>> = chunks.iter().map(|c| vec![0u32; c.code.len()]).collect();
            let taken = counts.iter().map(|row| vec![0u32; row.len()]).collect();
            let not_taken = counts.iter().map(|row| vec![0u32; row.len()]).collect();
            (counts, taken, not_taken)
        } else {
            (Vec::new(), Vec::new(), Vec::new())
        };
        RunCounters {
            chunks,
            counts,
            taken,
            not_taken,
            active,
        }
    }

    /// A permanently inactive guard: nothing is allocated, nothing merges.
    /// Used by the coverage-free monomorphisation of the interpreter loop.
    pub fn inactive(chunks: &'a [Chunk]) -> Self {
        RunCounters {
            chunks,
            counts: Vec::new(),
            taken: Vec::new(),
            not_taken: Vec::new(),
            active: false,
        }
    }

    /// Record one executed instruction. Only called when active.
    #[inline(always)]
    pub fn hit(&mut self, chunk: usize, ip: usize) {
        let c = &mut self.counts[chunk][ip];
        *c = c.saturating_add(1);
    }

    /// Record one conditional-jump outcome at `ip` (the conditional jump's
    /// own index): `taken` = branched to the target, `!taken` = fell through.
    /// Only called from the `COV=true` monomorphisation of the VM loop.
    #[inline(always)]
    pub fn branch(&mut self, chunk: usize, ip: usize, taken: bool) {
        let row = if taken {
            &mut self.taken[chunk]
        } else {
            &mut self.not_taken[chunk]
        };
        let c = &mut row[ip];
        *c = c.saturating_add(1);
    }
}

impl Drop for RunCounters<'_> {
    fn drop(&mut self) {
        if self.active {
            merge_with_branches(self.chunks, &self.counts, &self.taken, &self.not_taken);
        }
    }
}

/// True when two branch tables describe the same compiled sites.
fn same_branch_layout(a: &[BranchEntry], b: &[BranchEntry]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.ip == y.ip && x.target == y.target && x.line == y.line)
}

/// Fold one run's line counters into the global store (no branch data).
#[cfg(test)]
fn merge(chunks: &[Chunk], counts: &[Vec<u32>]) {
    merge_with_branches(chunks, counts, &[], &[]);
}

/// Fold one run's counters into the global store, merging with an existing
/// entry when the chunk name, line table and branch-site layout all match
/// exactly. `taken`/`not_taken` are indexed `[chunk][ip]` like `counts`.
fn merge_with_branches(
    chunks: &[Chunk],
    counts: &[Vec<u32>],
    taken: &[Vec<u32>],
    not_taken: &[Vec<u32>],
) {
    let mut store = lock_store();
    for (ci, (ch, cnts)) in chunks.iter().zip(counts.iter()).enumerate() {
        // Branch sites are exactly the conditional jumps of the compiled
        // chunk: stable bytecode-IP identities that survive optimizer passes,
        // and disappear with the instruction when the optimizer folds it away.
        let mut branches: Vec<BranchEntry> = Vec::new();
        for (ip, op) in ch.code.iter().enumerate() {
            let target = match op {
                Op::JumpIfFalse(t) | Op::JumpIfTrue(t) => *t,
                _ => continue,
            };
            branches.push(BranchEntry {
                ip: ip as u32,
                target,
                line: ch.lines.get(ip).copied().unwrap_or(0),
                taken: taken.get(ci).and_then(|v| v.get(ip)).copied().unwrap_or(0),
                not_taken: not_taken
                    .get(ci)
                    .and_then(|v| v.get(ip))
                    .copied()
                    .unwrap_or(0),
            });
        }
        match store
            .iter_mut()
            .find(|e| e.name == ch.name && e.lines == ch.lines && same_branch_layout(&e.branches, &branches))
        {
            Some(e) => {
                for (dst, src) in e.counts.iter_mut().zip(cnts.iter()) {
                    *dst = dst.saturating_add(*src);
                }
                for (dst, src) in e.branches.iter_mut().zip(branches.iter()) {
                    dst.taken = dst.taken.saturating_add(src.taken);
                    dst.not_taken = dst.not_taken.saturating_add(src.not_taken);
                }
            }
            None => store.push(ChunkEntry {
                name: ch.name.clone(),
                lines: ch.lines.clone(),
                counts: cnts.clone(),
                branches,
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

    fn compile_program(src: &str, optimize: bool) -> crate::bytecode::Program {
        let tokens = crate::lexer::lex(src).expect("lex");
        let stmts = crate::parser::parse_program(tokens).expect("parse");
        let mut program = crate::compiler::compile(&stmts).expect("compile");
        if optimize {
            crate::optimizer::optimize(&mut program);
        }
        program
    }

    /// Run a program with coverage armed and return its captured output.
    fn run_covered(program: &crate::bytecode::Program) -> String {
        enable();
        let mut machine = super::super::VM::new();
        machine.set_output_capture(true);
        machine.run_program(program).expect("run");
        disable();
        machine.take_output()
    }

    #[test]
    fn branch_counters_record_taken_and_not_taken_per_ip() {
        let _g = test_lock();
        reset();
        let ch = Chunk {
            name: "cov_test_branch_sites".to_string(),
            arity: 0,
            nlocals: 0,
            code: vec![Op::JumpIfFalse(2), Op::Nil, Op::JumpIfTrue(1)],
            consts: Vec::new(),
            lines: vec![4, 5, 6],
        };
        // Two branch sites on different IPs: ip 0 saw both outcomes, ip 2
        // was only ever reached without jumping.
        merge_with_branches(
            std::slice::from_ref(&ch),
            &[vec![3, 1, 3]],
            &[vec![2, 0, 0]],
            &[vec![1, 0, 3]],
        );

        let rep = branch_report();
        let mine: Vec<&BranchInfo> = rep
            .iter()
            .filter(|b| b.chunk == "cov_test_branch_sites")
            .collect();
        assert_eq!(mine.len(), 2);
        assert_eq!(
            (mine[0].ip, mine[0].target, mine[0].line, mine[0].taken, mine[0].not_taken),
            (0, 2, 4, 2, 1)
        );
        assert_eq!(
            (mine[1].ip, mine[1].target, mine[1].line, mine[1].taken, mine[1].not_taken),
            (2, 1, 6, 0, 3)
        );
        assert_eq!(branch_summary(), (3, 4));
        assert_eq!(branch_summary_text(), "branches covered 3/4 (75.0%)");

        // A second run of the same chunk adds both outcomes in place.
        merge_with_branches(
            std::slice::from_ref(&ch),
            &[vec![1, 1, 1]],
            &[vec![0, 0, 1]],
            &[vec![0, 0, 0]],
        );
        let rep = branch_report();
        let mine: Vec<&BranchInfo> = rep
            .iter()
            .filter(|b| b.chunk == "cov_test_branch_sites")
            .collect();
        assert_eq!(mine.len(), 2);
        assert_eq!((mine[0].taken, mine[0].not_taken), (2, 1));
        assert_eq!((mine[1].taken, mine[1].not_taken), (1, 3));
        assert_eq!(branch_summary(), (4, 4));
        reset();
    }

    #[test]
    fn if_else_records_both_arms_optimized() {
        let _g = test_lock();
        reset();
        let src = "fn pick(x) {\n\
                   \x20   if x > 0 {\n\
                   \x20       return 1;\n\
                   \x20   } else {\n\
                   \x20       return 2;\n\
                   \x20   }\n\
                   }\n\
                   print(pick(1));\n\
                   print(pick(-1));\n";
        let program = compile_program(src, true);
        assert_eq!(run_covered(&program), "1\n2\n");

        let rep = branch_report();
        let pick: Vec<&BranchInfo> = rep.iter().filter(|b| b.chunk == "pick").collect();
        assert!(!pick.is_empty(), "if condition must be a branch site: {:?}", rep);
        for b in &pick {
            assert!(b.taken > 0, "true-arm outcome never taken: {:?}", b);
            assert!(b.not_taken > 0, "false-arm outcome never taken: {:?}", b);
        }
        let (c, t) = branch_summary();
        assert!(t >= 2 && c >= 2 && c <= t, "sane branch summary {}/{}", c, t);
        reset();
    }

    #[test]
    fn match_arms_track_by_ip_including_dead_arm() {
        let _g = test_lock();
        reset();
        // Both comparison arms share one source line; the dead `2` arm is
        // never selected, and its site is still reported with zero counts.
        let src = "fn name(n) { return match n { 1 => \"one\", 2 => \"two\", _ => \"other\" }; }\n\
                   print(name(1));\n\
                   print(name(1));\n";

        // Unoptimized: match compares compile to `Eq; JumpIfTrue(arm)`, so
        // the selected arm's jump is taken twice and the dead arm is never
        // even evaluated.
        let plain = compile_program(src, false);
        assert_eq!(run_covered(&plain), "one\none\n");
        let rep = branch_report();
        let arms: Vec<&BranchInfo> = rep.iter().filter(|b| b.chunk == "name").collect();
        assert!(arms.len() >= 2, "expected two arm tests, got {:?}", arms);
        assert_eq!(arms[0].taken, 2, "selected arm: {:?}", arms[0]);
        assert!(arms.iter().any(|b| b.taken == 0 && b.not_taken == 0));

        // Optimized: the optimizer may invert an arm test (jump on mismatch);
        // the same sites remain, keyed by IP, and each arm's selection is
        // still observable in its taken/not-taken split.
        reset();
        let program = compile_program(src, true);
        assert_eq!(run_covered(&program), "one\none\n");
        let rep = branch_report();
        let arms: Vec<&BranchInfo> = rep.iter().filter(|b| b.chunk == "name").collect();
        assert!(arms.len() >= 2, "expected two arm tests, got {:?}", arms);
        assert!(
            arms.iter().all(|b| b.line == 1),
            "all arms compile to the same source line: {:?}",
            arms
        );
        let mut ips: Vec<u32> = arms.iter().map(|b| b.ip).collect();
        ips.sort_unstable();
        ips.dedup();
        assert_eq!(ips.len(), arms.len(), "each arm must keep its own IP");
        let evaluated = arms.iter().filter(|b| b.taken + b.not_taken > 0).count();
        let dead = arms
            .iter()
            .filter(|b| b.taken == 0 && b.not_taken == 0)
            .count();
        assert_eq!(evaluated, 1, "only the first arm test runs: {:?}", arms);
        assert_eq!(dead, arms.len() - 1, "later arm tests stay dead: {:?}", arms);
        let hit = arms.iter().find(|b| b.taken + b.not_taken > 0).unwrap();
        assert_eq!(hit.taken + hit.not_taken, 2, "evaluated twice: {:?}", hit);
        assert!(hit.taken == 0 || hit.not_taken == 0, "one outcome only: {:?}", hit);
        reset();
    }

    #[test]
    fn short_circuit_rhs_evaluated_vs_skipped() {
        let _g = test_lock();
        reset();
        let src = "fn decide(x) {\n\
                   \x20   if x > 0 && x < 10 {\n\
                   \x20       return \"in\";\n\
                   \x20   }\n\
                   \x20   if x < 0 || x > 100 {\n\
                   \x20       return \"out\";\n\
                   \x20   }\n\
                   \x20   return \"mid\";\n\
                   }\n\
                   print(decide(5));\n\
                   print(decide(20));\n\
                   print(decide(-5));\n\
                   print(decide(200));\n";
        let program = compile_program(src, true);
        assert_eq!(run_covered(&program), "in\nmid\nout\nout\n");

        let rep = branch_report();
        let decide: Vec<&BranchInfo> = rep.iter().filter(|b| b.chunk == "decide").collect();
        // Line 2 carries the `&&` short-circuit jump (lowest IP) followed by
        // the `if` jump. The RHS was skipped once (lhs false for -5) and
        // evaluated three times (lhs true for 5, 20, 200).
        let mut and_sites: Vec<&BranchInfo> = decide.iter().filter(|b| b.line == 2).copied().collect();
        and_sites.sort_by_key(|b| b.ip);
        assert!(and_sites.len() >= 2, "expected && and if sites: {:?}", and_sites);
        assert_eq!(and_sites[0].taken, 1, "short-circuit skips: {:?}", and_sites[0]);
        assert_eq!(and_sites[0].not_taken, 3, "RHS evaluations: {:?}", and_sites[0]);

        // Line 5 carries the `||` short-circuit jump. Reached for 20, -5 and
        // 200: lhs true once (-5, skips RHS), false twice (20, 200 evaluate).
        let mut or_sites: Vec<&BranchInfo> = decide.iter().filter(|b| b.line == 5).copied().collect();
        or_sites.sort_by_key(|b| b.ip);
        assert!(or_sites.len() >= 2, "expected || and if sites: {:?}", or_sites);
        assert_eq!(or_sites[0].taken, 1, "short-circuit skips: {:?}", or_sites[0]);
        assert_eq!(or_sites[0].not_taken, 2, "RHS evaluations: {:?}", or_sites[0]);
        assert!(or_sites.iter().all(|b| b.taken > 0 && b.not_taken > 0));
        reset();
    }

    #[test]
    fn optimizer_folded_branch_disappears() {
        let _g = test_lock();
        reset();
        let src = "let x = 1;\nif true {\n    x = 2;\n}\nprint(x);\n";

        // Unoptimized: the constant condition is still a conditional jump,
        // only its fall-through outcome is ever observed.
        let plain = compile_program(src, false);
        assert_eq!(run_covered(&plain), "2\n");
        let rep = branch_report();
        let main: Vec<&BranchInfo> = rep.iter().filter(|b| b.chunk == "<main>").collect();
        assert_eq!(main.len(), 1, "plain if true must have one branch: {:?}", main);
        assert_eq!((main[0].taken, main[0].not_taken), (0, 1));

        // Optimized: the branch is folded away entirely, so no stale site
        // remains and the summary stays coherent.
        reset();
        let folded = compile_program(src, true);
        assert_eq!(run_covered(&folded), "2\n");
        let rep = branch_report();
        assert!(
            rep.iter().all(|b| b.chunk != "<main>"),
            "folded branch must vanish: {:?}",
            rep
        );
        let (tc, tt) = branch_summary();
        assert!(tt == 0 || (tc <= tt), "coherent summary {}/{}", tc, tt);
        reset();
    }
}
