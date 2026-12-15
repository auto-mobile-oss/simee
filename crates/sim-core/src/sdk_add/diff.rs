//! A unified diff of one file's change, for the plan's preview.

const CONTEXT: usize = 3;
/// Past this many lines in the changed middle the diff is one delete and one insert.
const LCS_LIMIT: usize = 1_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Keep,
    Del,
    Add,
}

/// The unified diff of `before` (`None` for a new file) to `after` under `path`. Empty when
/// nothing changed.
pub fn unified(path: &str, before: Option<&str>, after: &str) -> String {
    // Lines keep their endings, so CRLF and a missing final newline are part of the comparison.
    let old: Vec<&str> = before.map(|b| b.split_inclusive('\n').collect()).unwrap_or_default();
    let new: Vec<&str> = after.split_inclusive('\n').collect();
    if before.is_some() && old == new {
        return String::new();
    }
    let ops = ops(&old, &new);
    let mut out = String::new();
    match before {
        Some(_) => out.push_str(&format!("--- a/{path}\n")),
        None => out.push_str("--- /dev/null\n"),
    }
    out.push_str(&format!("+++ b/{path}\n"));
    let changed: Vec<usize> = ops.iter().enumerate().filter(|(_, o)| o.0 != Kind::Keep).map(|(i, _)| i).collect();
    let mut k = 0;
    while k < changed.len() {
        let mut end = k;
        while end + 1 < changed.len() && changed[end + 1] - changed[end] <= 2 * CONTEXT + 1 {
            end += 1;
        }
        let from = changed[k].saturating_sub(CONTEXT);
        let to = (changed[end] + CONTEXT + 1).min(ops.len());
        let slice = &ops[from..to];
        let old_start = ops[..from].iter().filter(|o| o.0 != Kind::Add).count();
        let new_start = ops[..from].iter().filter(|o| o.0 != Kind::Del).count();
        let old_len = slice.iter().filter(|o| o.0 != Kind::Add).count();
        let new_len = slice.iter().filter(|o| o.0 != Kind::Del).count();
        out.push_str(&format!("@@ -{} +{} @@\n", range(old_start, old_len), range(new_start, new_len)));
        for (kind, line) in slice {
            out.push(match kind {
                Kind::Keep => ' ',
                Kind::Del => '-',
                Kind::Add => '+',
            });
            out.push_str(line);
            if !line.ends_with('\n') {
                out.push_str("\n\\ No newline at end of file\n");
            }
        }
        k = end + 1;
    }
    out
}

/// `start,len` of a hunk side, 1-based, with the unified format's rules for an empty side.
fn range(start: usize, len: usize) -> String {
    match len {
        0 => format!("{start},0"),
        1 => format!("{}", start + 1),
        _ => format!("{},{}", start + 1, len),
    }
}

fn ops<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<(Kind, &'a str)> {
    let pre = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let suf = old[pre..].iter().rev().zip(new[pre..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (om, nm) = (&old[pre..old.len() - suf], &new[pre..new.len() - suf]);
    let mut ops: Vec<(Kind, &str)> = old[..pre].iter().map(|l| (Kind::Keep, *l)).collect();
    if om.len().saturating_mul(nm.len()) > LCS_LIMIT {
        ops.extend(om.iter().map(|l| (Kind::Del, *l)));
        ops.extend(nm.iter().map(|l| (Kind::Add, *l)));
    } else {
        // Longest common subsequence table of the changed middle.
        let (n, m) = (om.len(), nm.len());
        let mut t = vec![vec![0usize; m + 1]; n + 1];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                t[i][j] = if om[i] == nm[j] { t[i + 1][j + 1] + 1 } else { t[i + 1][j].max(t[i][j + 1]) };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n || j < m {
            if i < n && j < m && om[i] == nm[j] {
                ops.push((Kind::Keep, om[i]));
                i += 1;
                j += 1;
            } else if i < n && (j == m || t[i + 1][j] >= t[i][j + 1]) {
                ops.push((Kind::Del, om[i]));
                i += 1;
            } else {
                ops.push((Kind::Add, nm[j]));
                j += 1;
            }
        }
    }
    ops.extend(old[old.len() - suf..].iter().map(|l| (Kind::Keep, *l)));
    ops
}
