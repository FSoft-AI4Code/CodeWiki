//! A port of the parts of CPython 3.12's `difflib` the source uses (updater/graph_diff.py):
//! `SequenceMatcher(None, a, b, autojunk=..)` with its matching blocks and opcodes, `ratio()`, and
//! `unified_diff`. No junk function is ever given, so only the "popular" rule of `autojunk` applies.

use std::collections::HashMap;
use std::hash::Hash;

/// A matching block: `a[i..i + size] == b[j..j + size]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Match {
    i: usize,
    j: usize,
    size: usize,
}

/// One opcode of `get_opcodes()`: what turns `a[i1..i2]` into `b[j1..j2]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tag {
    Equal,
    Replace,
    Delete,
    Insert,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Opcode {
    tag: Tag,
    i1: usize,
    i2: usize,
    j1: usize,
    j2: usize,
}

/// `difflib.SequenceMatcher(None, a, b, autojunk)`.
struct SequenceMatcher<'a, T> {
    a: &'a [T],
    b: &'a [T],
    /// The positions of each element of `b` (`b2j`), less the popular ones.
    b2j: HashMap<&'a T, Vec<usize>>,
}

impl<'a, T: Eq + Hash> SequenceMatcher<'a, T> {
    fn new(a: &'a [T], b: &'a [T], autojunk: bool) -> Self {
        let mut b2j: HashMap<&'a T, Vec<usize>> = HashMap::new();
        for (i, elt) in b.iter().enumerate() {
            b2j.entry(elt).or_default().push(i);
        }
        // Popular elements (more than 1% of a `b` of 200 or more) are dropped from `b2j`; they are not
        // junk, so a match can still be extended over them.
        let n = b.len();
        if autojunk && n >= 200 {
            let ntest = n / 100 + 1;
            b2j.retain(|_, idxs| idxs.len() <= ntest);
        }
        SequenceMatcher { a, b, b2j }
    }

    /// `find_longest_match(alo, ahi, blo, bhi)`: the longest block, the earliest in `a`, then in `b`.
    fn find_longest_match(&self, alo: usize, ahi: usize, blo: usize, bhi: usize) -> Match {
        let (a, b) = (self.a, self.b);
        let (mut besti, mut bestj, mut bestsize) = (alo, blo, 0usize);
        let mut j2len: HashMap<usize, usize> = HashMap::new();
        for (i, elt) in a.iter().enumerate().take(ahi).skip(alo) {
            let mut newj2len: HashMap<usize, usize> = HashMap::new();
            if let Some(indices) = self.b2j.get(elt) {
                for &j in indices {
                    if j < blo {
                        continue;
                    }
                    if j >= bhi {
                        break;
                    }
                    let prev = if j == 0 {
                        0
                    } else {
                        j2len.get(&(j - 1)).copied().unwrap_or(0)
                    };
                    let k = prev + 1;
                    newj2len.insert(j, k);
                    if k > bestsize {
                        besti = i + 1 - k;
                        bestj = j + 1 - k;
                        bestsize = k;
                    }
                }
            }
            j2len = newj2len;
        }
        // Extend over equal elements at both ends (with no junk, the popular ones are what this finds).
        while besti > alo && bestj > blo && a[besti - 1] == b[bestj - 1] {
            besti -= 1;
            bestj -= 1;
            bestsize += 1;
        }
        while besti + bestsize < ahi
            && bestj + bestsize < bhi
            && a[besti + bestsize] == b[bestj + bestsize]
        {
            bestsize += 1;
        }
        Match {
            i: besti,
            j: bestj,
            size: bestsize,
        }
    }

    /// `get_matching_blocks()`: sorted, adjacent blocks merged, ending with `(len(a), len(b), 0)`.
    fn get_matching_blocks(&self) -> Vec<Match> {
        let (la, lb) = (self.a.len(), self.b.len());
        let mut queue = vec![(0, la, 0, lb)];
        let mut blocks = Vec::new();
        while let Some((alo, ahi, blo, bhi)) = queue.pop() {
            let m = self.find_longest_match(alo, ahi, blo, bhi);
            if m.size > 0 {
                blocks.push(m);
                if alo < m.i && blo < m.j {
                    queue.push((alo, m.i, blo, m.j));
                }
                if m.i + m.size < ahi && m.j + m.size < bhi {
                    queue.push((m.i + m.size, ahi, m.j + m.size, bhi));
                }
            }
        }
        blocks.sort();
        let mut merged = Vec::with_capacity(blocks.len() + 1);
        let (mut i1, mut j1, mut k1) = (0, 0, 0);
        for m in blocks {
            if i1 + k1 == m.i && j1 + k1 == m.j {
                k1 += m.size;
            } else {
                if k1 > 0 {
                    merged.push(Match {
                        i: i1,
                        j: j1,
                        size: k1,
                    });
                }
                (i1, j1, k1) = (m.i, m.j, m.size);
            }
        }
        if k1 > 0 {
            merged.push(Match {
                i: i1,
                j: j1,
                size: k1,
            });
        }
        merged.push(Match {
            i: la,
            j: lb,
            size: 0,
        });
        merged
    }

    /// `get_opcodes()`
    fn get_opcodes(&self) -> Vec<Opcode> {
        let (mut i, mut j) = (0, 0);
        let mut answer = Vec::new();
        for m in self.get_matching_blocks() {
            let tag = if i < m.i && j < m.j {
                Some(Tag::Replace)
            } else if i < m.i {
                Some(Tag::Delete)
            } else if j < m.j {
                Some(Tag::Insert)
            } else {
                None
            };
            if let Some(tag) = tag {
                answer.push(Opcode {
                    tag,
                    i1: i,
                    i2: m.i,
                    j1: j,
                    j2: m.j,
                });
            }
            i = m.i + m.size;
            j = m.j + m.size;
            if m.size > 0 {
                answer.push(Opcode {
                    tag: Tag::Equal,
                    i1: m.i,
                    i2: i,
                    j1: m.j,
                    j2: j,
                });
            }
        }
        answer
    }

    /// `get_grouped_opcodes(n)`: hunks with up to `n` lines of context.
    fn get_grouped_opcodes(&self, n: usize) -> Vec<Vec<Opcode>> {
        let mut codes = self.get_opcodes();
        if codes.is_empty() {
            codes.push(Opcode {
                tag: Tag::Equal,
                i1: 0,
                i2: 1,
                j1: 0,
                j2: 1,
            });
        }
        if let Some(first) = codes.first_mut() {
            if first.tag == Tag::Equal {
                first.i1 = first.i1.max(first.i2.saturating_sub(n));
                first.j1 = first.j1.max(first.j2.saturating_sub(n));
            }
        }
        if let Some(last) = codes.last_mut() {
            if last.tag == Tag::Equal {
                last.i2 = last.i2.min(last.i1 + n);
                last.j2 = last.j2.min(last.j1 + n);
            }
        }
        let nn = n + n;
        let mut groups = Vec::new();
        let mut group = Vec::new();
        for code in codes {
            let Opcode {
                tag,
                mut i1,
                i2,
                mut j1,
                j2,
            } = code;
            if tag == Tag::Equal && i2 - i1 > nn {
                group.push(Opcode {
                    tag,
                    i1,
                    i2: i2.min(i1 + n),
                    j1,
                    j2: j2.min(j1 + n),
                });
                groups.push(std::mem::take(&mut group));
                i1 = i1.max(i2.saturating_sub(n));
                j1 = j1.max(j2.saturating_sub(n));
            }
            group.push(Opcode {
                tag,
                i1,
                i2,
                j1,
                j2,
            });
        }
        if !group.is_empty() && !(group.len() == 1 && group[0].tag == Tag::Equal) {
            groups.push(group);
        }
        groups
    }

    /// `ratio()`: `2.0 * M / T`, 1.0 when both are empty.
    fn ratio(&self) -> f64 {
        let matches: usize = self.get_matching_blocks().iter().map(|m| m.size).sum();
        let length = self.a.len() + self.b.len();
        if length > 0 {
            2.0 * matches as f64 / length as f64
        } else {
            1.0
        }
    }
}

/// `difflib.SequenceMatcher(None, a, b, autojunk=False).ratio()`.
pub fn sequence_ratio<T: Eq + Hash>(a: &[T], b: &[T]) -> f64 {
    SequenceMatcher::new(a, b, false).ratio()
}

/// `_format_range_unified(start, stop)`: `3`, `3,4` or `2,0` (an empty range names the line before it).
fn format_range_unified(start: usize, stop: usize) -> String {
    let mut beginning = start + 1;
    let length = stop - start;
    if length == 1 {
        return beginning.to_string();
    }
    if length == 0 {
        beginning -= 1;
    }
    format!("{beginning},{length}")
}

/// `difflib.unified_diff(a, b, fromfile=.., tofile=.., n=n)` with the default `lineterm="\n"` and no
/// dates: the pieces it yields, in order (`"".join(..)` of them is the diff). The lines keep their own
/// ends (`splitlines(keepends=True)`), so a last line without one stays without one. Equal inputs give
/// no pieces at all.
pub fn unified_diff(a: &[&str], b: &[&str], fromfile: &str, tofile: &str, n: usize) -> Vec<String> {
    let matcher = SequenceMatcher::new(a, b, true);
    let mut out = Vec::new();
    for (index, group) in matcher.get_grouped_opcodes(n).iter().enumerate() {
        if index == 0 {
            out.push(format!("--- {fromfile}\n"));
            out.push(format!("+++ {tofile}\n"));
        }
        let (first, last) = (group[0], group[group.len() - 1]);
        out.push(format!(
            "@@ -{} +{} @@\n",
            format_range_unified(first.i1, last.i2),
            format_range_unified(first.j1, last.j2)
        ));
        for code in group {
            if code.tag == Tag::Equal {
                out.extend(a[code.i1..code.i2].iter().map(|line| format!(" {line}")));
                continue;
            }
            if matches!(code.tag, Tag::Replace | Tag::Delete) {
                out.extend(a[code.i1..code.i2].iter().map(|line| format!("-{line}")));
            }
            if matches!(code.tag, Tag::Replace | Tag::Insert) {
                out.extend(b[code.j1..code.j2].iter().map(|line| format!("+{line}")));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values are CPython 3.12's.

    #[test]
    fn difflib_ratio() {
        let a: Vec<&str> = "def foo ( x ) : return x + 1".split(' ').collect();
        let b: Vec<&str> = "def foo ( x , y ) : return x + y".split(' ').collect();
        assert_eq!(sequence_ratio(&a, &b), 0.8181818181818182);
        let a: Vec<char> = "abxcd".chars().collect();
        let b: Vec<char> = "abcd".chars().collect();
        assert_eq!(sequence_ratio(&a, &b), 0.8888888888888888);
        let empty: [&str; 0] = [];
        assert_eq!(sequence_ratio(&empty, &empty), 1.0);
    }

    fn lines(text: &str) -> Vec<&str> {
        text.split_inclusive('\n').collect()
    }

    #[test]
    fn difflib_unified_diff() {
        let old = lines("line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\nline9\nend");
        let new =
            lines("line1\nLINE2\nline3\nline4\nline5\nline6\nline7\nline8\nline9\nend\nextra");
        assert_eq!(
            unified_diff(&old, &new, "a/x", "b/x", 2).concat(),
            "--- a/x\n+++ b/x\n@@ -1,4 +1,4 @@\n line1\n-line2\n+LINE2\n line3\n line4\n@@ -8,3 +8,4 @@\n line8\n line9\n-end+end\n+extra"
        );
        assert_eq!(
            unified_diff(&[], &["a\n", "b"], "a/x", "b/x", 2).concat(),
            "--- a/x\n+++ b/x\n@@ -0,0 +1,2 @@\n+a\n+b"
        );
        assert_eq!(
            unified_diff(&["a\n", "b\n"], &[], "a/x", "b/x", 2).concat(),
            "--- a/x\n+++ b/x\n@@ -1,2 +0,0 @@\n-a\n-b\n"
        );
        assert!(unified_diff(&["a\n"], &["a\n"], "a/x", "b/x", 2).is_empty());
    }

    #[test]
    fn difflib_unified_diff_autojunk() {
        // 300 lines of three kinds: each is "popular" in `b`, so only the extension over equal lines
        // finds matches, and Python gives this one large hunk.
        let a_text: Vec<String> = (0..300).map(|i| format!("x{}\n", i % 3)).collect();
        let mut b_text = a_text.clone();
        b_text[150] = "changed\n".to_string();
        let a: Vec<&str> = a_text.iter().map(String::as_str).collect();
        let b: Vec<&str> = b_text.iter().map(String::as_str).collect();
        let mut want = String::from("--- a\n+++ b\n@@ -149,152 +149,152 @@\n x1\n x2\n");
        for i in 150..300 {
            want.push_str(&format!("-x{}\n", i % 3));
        }
        want.push_str("+changed\n");
        for i in 151..300 {
            want.push_str(&format!("+x{}\n", i % 3));
        }
        assert_eq!(unified_diff(&a, &b, "a", "b", 2).concat(), want);
    }
}
