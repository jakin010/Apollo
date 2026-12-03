use super::align::{Cut, GARBLED, Seen, is_fragment};

/// A line of text read from one band of an image.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Line {
    /// Which band it came from.
    pub(super) band: usize,
    pub(super) text: String,
    /// The probability of its least likely token.
    pub(super) score: f32,
}

impl Line {
    /// The lines of all bands (given band by band, each band's in reading order),
    /// top to bottom, each line once. Neighbouring bands overlap, so a line there
    /// is read twice, and a line cut by a band's edge reads as a fragment (slanted
    /// text) or garbled (cut through its glyphs, read uncertainly).
    ///
    /// - **Copies:** each band is aligned with the next ([`Self::align`]): the lines
    ///   they share end the one band's list and start the next's, in the same
    ///   order.
    /// - **Groups:** a line and its copies form a group, the strongest copies
    ///   joined first. A middle-band line is cut at one edge at most (a line is
    ///   shorter than the bands' quarter-height offset), so it is a cut copy in
    ///   one pair only. Two confident whole lines with different text are
    ///   different lines, so no group joins them.
    /// - **Output:** each group gives its best copy (no fragment of a confident
    ///   longer one, then the best scored), placed in every band's own order.
    ///
    /// A line that is a prefix or suffix (a third of it or more) of the next
    /// band's edge line is taken for a fragment of it: "haha" just above a
    /// "hahaha" that only lower bands read merges into it, as a slanted cut would
    /// (its words stay in the text).
    pub(super) fn merge(lines: Vec<Self>) -> Vec<String> {
        let key = |text: &str| -> Vec<char> {
            text.chars()
                .filter(|c| !c.is_whitespace())
                .flat_map(char::to_lowercase)
                .collect()
        };
        let lines: Vec<Self> = lines
            .into_iter()
            .filter(|l| !key(&l.text).is_empty())
            .collect();
        let keys: Vec<Vec<char>> = lines.iter().map(|l| key(&l.text)).collect();
        let confident = |i: usize| lines[i].score >= GARBLED;
        let bands = lines.iter().map(|l| l.band + 1).max().unwrap_or(0);
        let by_band: Vec<Vec<usize>> = (0..bands)
            .map(|b| (0..lines.len()).filter(|&i| lines[i].band == b).collect())
            .collect();

        // Copies between neighbouring bands: (line, line, weight, the cut copy).
        let mut copies: Vec<(usize, usize, f64, Option<usize>)> = Vec::new();
        for pair in by_band.windows(2) {
            let (upper, lower) = (&pair[0], &pair[1]);
            let seen = |band: &[usize]| -> Vec<Seen<'_>> {
                band.iter()
                    .map(|&i| (keys[i].as_slice(), lines[i].score))
                    .collect()
            };
            for (a, b, weight, cut) in Self::align(&seen(upper), &seen(lower)) {
                let (a, b) = (upper[a], lower[b]);
                let cut = cut.map(|side| match side {
                    Cut::Upper => a,
                    Cut::Lower => b,
                });
                copies.push((a, b, weight, cut));
            }
        }
        // A middle-band line is cut at one edge at most: keep its best pair.
        let strongest_cut = |line: usize| {
            copies
                .iter()
                .filter(|c| c.3 == Some(line))
                .map(|c| c.2)
                .fold(f64::NEG_INFINITY, f64::max)
        };
        let mut copies: Vec<_> = copies
            .iter()
            .copied()
            .filter(|&(_, _, weight, cut)| {
                cut.is_none_or(|line| {
                    lines[line].band == 0
                        || lines[line].band + 1 == bands
                        || weight >= strongest_cut(line)
                })
            })
            .collect();
        // Strongest first (a stable sort keeps the bands' order on ties).
        copies.sort_by(|x, y| y.2.total_cmp(&x.2));

        // A member is whole unless it is a fragment of a confident longer one.
        let whole = |m: usize, group: &[usize]| {
            !group.iter().any(|&o| {
                keys[m].len() < keys[o].len() && confident(o) && is_fragment(&keys[m], &keys[o])
            })
        };
        let mut group_of: Vec<usize> = (0..lines.len()).collect();
        let mut groups: Vec<Vec<usize>> = (0..lines.len()).map(|i| vec![i]).collect();
        for (a, b, _, _) in copies {
            let (ga, gb) = (group_of[a], group_of[b]);
            if ga != gb {
                let joined: Vec<usize> = groups[ga].iter().chain(&groups[gb]).copied().collect();
                let mut texts = joined
                    .iter()
                    .filter(|&&m| confident(m) && whole(m, &joined))
                    .map(|&m| &keys[m]);
                let first = texts.next();
                if texts.any(|t| Some(t) != first) {
                    continue;
                }
                let (keep, gone) = (ga.min(gb), ga.max(gb));
                for &m in &groups[gone] {
                    group_of[m] = keep;
                }
                groups[keep] = joined;
                groups[gone].clear();
            }
        }

        // Place the groups: each band's order holds; where the bands leave a
        // choice, the line read in an upper band (or earlier in a band) first.
        let mut after: Vec<Vec<usize>> = vec![Vec::new(); lines.len()];
        let mut before = vec![0usize; lines.len()];
        for band in &by_band {
            for w in band.windows(2) {
                let (x, y) = (group_of[w[0]], group_of[w[1]]);
                if x != y && !after[x].contains(&y) {
                    after[x].push(y);
                    before[y] += 1;
                }
            }
        }
        let mut left: Vec<usize> = (0..lines.len())
            .filter(|&g| !groups[g].is_empty())
            .collect();
        let mut placed = Vec::with_capacity(left.len());
        while !left.is_empty() {
            // Groups are named by their first line, so the smallest that nothing
            // must precede (any, should the bands disagree).
            let at = left.iter().position(|&g| before[g] == 0).unwrap_or(0);
            let g = left.remove(at);
            for &next in &after[g] {
                before[next] = before[next].saturating_sub(1);
            }
            placed.push(g);
        }
        placed
            .into_iter()
            .map(|g| {
                let members = &groups[g];
                // The best scored whole copy; ties go to the earlier line.
                let best = members
                    .iter()
                    .copied()
                    .filter(|&m| whole(m, members))
                    .min_by(|&a, &b| lines[b].score.total_cmp(&lines[a].score).then(a.cmp(&b)))
                    .unwrap_or(members[0]);
                lines[best].text.clone()
            })
            .collect()
    }
}
