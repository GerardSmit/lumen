//! Questions about graphs whose nodes are numbers.
use alloc::{vec, vec::Vec};

/// The largest groups of `nodes` in which each leads to all others, a group behind those it leads to (Tarjan, without
/// recursion). `next(node, k)` is where the edge `k` of a node goes; edges to what is not in `nodes` do not count.
/// Every node is below `bound`. A group begins with the node that was reached first.
pub fn components(bound: usize, nodes: &[usize], next: impl Fn(usize, usize) -> Option<usize>) -> Vec<Vec<usize>> {
    const OUTSIDE: u32 = 0;
    const NEW: u32 = 1;
    let mut order = vec![OUTSIDE; bound];
    for &n in nodes { order[n] = NEW; }
    let (mut low, mut open) = (vec![0; bound], vec![false; bound]);
    let (mut stack, mut path, mut out) = (Vec::new(), Vec::new(), Vec::new());
    let mut reached = NEW;
    for &root in nodes {
        if order[root] != NEW { continue; }
        path.push((root, 0));
        while let Some(&mut (n, ref mut edge)) = path.last_mut() {
            if order[n] == NEW {
                reached += 1;
                (order[n], low[n], open[n]) = (reached, reached, true);
                stack.push(n);
            }
            if let Some(to) = next(n, *edge) {
                *edge += 1;
                match order[to] {
                    OUTSIDE => {}
                    NEW => path.push((to, 0)),
                    at if open[to] => low[n] = low[n].min(at),
                    _ => {}
                }
                continue;
            }
            path.pop();
            if let Some(&(before, _)) = path.last() { low[before] = low[before].min(low[n]); }
            if low[n] != order[n] { continue; }
            let from = stack.iter().rposition(|&x| x == n).unwrap_or(0);
            let group = stack.split_off(from);
            for &x in &group { open[x] = false; }
            out.push(group);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn groups(edges: &[&[usize]], nodes: &[usize]) -> Vec<Vec<usize>> { components(edges.len(), nodes, |n, k| edges[n].get(k).copied()) }

    #[test]
    fn a_group_comes_behind_those_it_leads_to() {
        // 0 and 1 lead to each other and to 2, which leads to the pair 3 and 4.
        let edges: [&[usize]; 5] = [&[1], &[0, 2], &[3], &[4], &[3]];
        assert_eq!(groups(&edges, &[0, 1, 2, 3, 4]), [vec![3, 4], vec![2], vec![0, 1]]);
        assert_eq!(groups(&edges, &[0, 2, 3]), [vec![0], vec![3], vec![2]]);
        assert!(groups(&edges, &[]).is_empty());
    }

    #[test]
    fn groups_agree_with_reachability() {
        const N: usize = 7;
        let mut seed = 1u32;
        for _ in 0..300 {
            let mut edges = vec![Vec::new(); N];
            for _ in 0..10 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                edges[(seed >> 8) as usize % N].push((seed >> 20) as usize % N);
            }
            let mut leads = [[false; N]; N];
            for n in 0..N { leads[n][n] = true; }
            for _ in 0..N { for a in 0..N { for &b in &edges[a] { for c in 0..N { leads[a][c] |= leads[b][c]; } } } }
            let found = components(N, &[3, 1, 0, 2, 4, 6, 5], |n, k| edges[n].get(k).copied());
            let mut at = [usize::MAX; N];
            for (g, group) in found.iter().enumerate() { for &n in group { assert_eq!(core::mem::replace(&mut at[n], g), usize::MAX); } }
            for a in 0..N {
                for b in 0..N {
                    assert_eq!(at[a] == at[b], leads[a][b] && leads[b][a]);
                    assert!(!leads[a][b] || at[b] <= at[a]);
                }
            }
        }
    }
}
