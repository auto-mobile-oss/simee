//! The runs side by side, and how few forms make up most of what runs.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::io;

/// One row per form and one column per run: executions after the kernel starts (`Loader` rows, the
/// firmware's, are left out). Then the places that ran it.
pub fn merge(runs: &[&str]) -> io::Result<String> {
    let mut names = Vec::new();
    let mut rows: BTreeMap<String, (String, Vec<u64>, Vec<String>)> = BTreeMap::new();
    for (n, run) in runs.iter().enumerate() {
        let (name, file) = run.split_once('=').ok_or_else(|| io::Error::other(format!("{run}: expected NAME=FILE")))?;
        names.push(name);
        for line in std::fs::read_to_string(file)?.lines().filter(|l| !l.starts_with('#')) {
            let f: Vec<&str> = line.split('\t').collect();
            let [form, feature, place, executed, _] = f[..] else { continue };
            let (false, Ok(executed)) = (place == "Loader", executed.parse::<u64>()) else { continue };
            let row = rows.entry(form.into()).or_insert_with(|| (feature.into(), vec![0; runs.len()], Vec::new()));
            row.1[n] += executed;
            if !row.2.iter().any(|p| p == place) {
                row.2.push(place.into());
            }
        }
    }
    let mut out = format!("form\tfeature\tplaces\t{}\n", names.join("\t"));
    let mut rows: Vec<_> = rows.into_iter().collect();
    rows.sort_by_key(|(form, (_, counts, _))| (std::cmp::Reverse(counts.iter().sum::<u64>()), form.clone()));
    for (form, (feature, counts, mut places)) in rows {
        places.sort();
        let counts: Vec<String> = counts.iter().map(u64::to_string).collect();
        let _ = writeln!(out, "{form}\t{feature}\t{}\t{}", places.join(","), counts.join("\t"));
    }
    Ok(out)
}

/// For each count column of [`merge`]'s table, and for their sum of shares: the forms seen, and how
/// many of the most frequent make up each share of the executions.
pub fn head(table: &str) -> String {
    let mut lines = table.lines().filter(|l| !l.starts_with('#'));
    let names: Vec<&str> = lines.next().unwrap_or_default().split('\t').skip(3).collect();
    let mut columns: Vec<Vec<u64>> = vec![Vec::new(); names.len()];
    for line in lines {
        for (column, n) in columns.iter_mut().zip(line.split('\t').skip(3)) {
            column.push(n.parse().unwrap_or(0));
        }
    }
    let mut out =
        String::from("| Run | Instructions | Forms | 90% | 99% | 99.9% | 99.99% |\n| --- | --- | --- | --- | --- | --- | --- |\n");
    for (name, mut counts) in names.iter().zip(columns) {
        counts.retain(|n| *n > 0);
        counts.sort_unstable_by(|a, b| b.cmp(a));
        let total: u64 = counts.iter().sum();
        let _ = write!(out, "| {name} | {total} | {} |", counts.len());
        for share in [0.9, 0.99, 0.999, 0.9999] {
            let _ = write!(out, " {} |", forms_for(&counts, total, share));
        }
        out.push('\n');
    }
    out
}

/// How many of `counts`, largest first, reach `share` of `total`.
fn forms_for(counts: &[u64], total: u64, share: f64) -> usize {
    let want = (total as f64 * share).ceil() as u64;
    let mut sum = 0;
    counts.iter().take_while(|n| (sum < want, sum += **n).0).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_the_forms_that_make_up_a_share() {
        assert_eq!(forms_for(&[90, 9, 1], 100, 0.9), 1);
        assert_eq!(forms_for(&[90, 9, 1], 100, 0.99), 2);
        assert_eq!(forms_for(&[90, 9, 1], 100, 0.999), 3);
        assert_eq!(forms_for(&[], 0, 0.9), 0);
    }

    #[test]
    fn head_reads_every_run() {
        let t = "form\tfeature\tplaces\ta\tb\nMov\tX\tKernel\t9\t0\nAdd\tX\tKernel\t1\t4\n";
        assert!(head(t).contains("| a | 10 | 2 | 1 | 2 | 2 | 2 |\n| b | 4 | 1 | 1 | 1 | 1 | 1 |"), "{}", head(t));
    }
}
