use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub(crate) fn find_cycles<N: Ord + Clone>(edges: &BTreeMap<N, BTreeSet<N>>) -> Vec<Vec<N>> {
    strongly_connected(edges)
        .into_iter()
        .filter_map(|component| shortest_cycle(edges, &component))
        .collect()
}

fn successors<'a, N: Ord>(
    edges: &'a BTreeMap<N, BTreeSet<N>>,
    node: &N,
) -> impl Iterator<Item = &'a N> {
    edges.get(node).into_iter().flatten()
}

fn shortest_cycle<N: Ord + Clone>(
    edges: &BTreeMap<N, BTreeSet<N>>,
    component: &BTreeSet<N>,
) -> Option<Vec<N>> {
    let start = component.first()?;
    let mut parents: BTreeMap<&N, &N> = BTreeMap::new();
    let mut queue = VecDeque::from([start]);
    while let Some(node) = queue.pop_front() {
        for next in successors(edges, node).filter(|next| component.contains(*next)) {
            if next == start {
                let mut cycle = vec![node.clone()];
                let mut current = node;
                while current != start {
                    current = parents[current];
                    cycle.push(current.clone());
                }
                cycle.reverse();
                return Some(cycle);
            }
            if !parents.contains_key(next) {
                parents.insert(next, node);
                queue.push_back(next);
            }
        }
    }
    None
}

fn strongly_connected<N: Ord + Clone>(edges: &BTreeMap<N, BTreeSet<N>>) -> Vec<BTreeSet<N>> {
    struct Tarjan<'a, N: Ord> {
        edges: &'a BTreeMap<N, BTreeSet<N>>,
        next_index: usize,
        index: BTreeMap<&'a N, usize>,
        low: BTreeMap<&'a N, usize>,
        stack: Vec<&'a N>,
        on_stack: BTreeSet<&'a N>,
        components: Vec<BTreeSet<N>>,
    }

    impl<'a, N: Ord + Clone> Tarjan<'a, N> {
        fn visit(&mut self, node: &'a N) {
            self.index.insert(node, self.next_index);
            self.low.insert(node, self.next_index);
            self.next_index += 1;
            self.stack.push(node);
            self.on_stack.insert(node);
            for next in successors(self.edges, node) {
                if !self.index.contains_key(next) {
                    self.visit(next);
                    let low = self.low[node].min(self.low[next]);
                    self.low.insert(node, low);
                } else if self.on_stack.contains(next) {
                    let low = self.low[node].min(self.index[next]);
                    self.low.insert(node, low);
                }
            }
            if self.low[node] == self.index[node] {
                let mut component = BTreeSet::new();
                while let Some(member) = self.stack.pop() {
                    self.on_stack.remove(member);
                    component.insert(member.clone());
                    if member == node {
                        break;
                    }
                }
                self.components.push(component);
            }
        }
    }

    let mut tarjan = Tarjan {
        edges,
        next_index: 0,
        index: BTreeMap::new(),
        low: BTreeMap::new(),
        stack: Vec::new(),
        on_stack: BTreeSet::new(),
        components: Vec::new(),
    };
    for node in edges.keys() {
        if !tarjan.index.contains_key(node) {
            tarjan.visit(node);
        }
    }
    let mut components = tarjan.components;
    components.sort();
    components
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(
        pairs: &[(&'static str, &'static str)],
    ) -> BTreeMap<&'static str, BTreeSet<&'static str>> {
        let mut edges: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
        for (from, to) in pairs {
            edges.entry(*from).or_default().insert(*to);
        }
        edges
    }

    #[test]
    fn acyclic_graphs_have_no_cycles() {
        assert!(find_cycles(&graph(&[("a", "b"), ("b", "c"), ("a", "c")])).is_empty());
    }

    #[test]
    fn self_loops_are_cycles() {
        assert_eq!(find_cycles(&graph(&[("a", "a")])), vec![vec!["a"]]);
    }

    #[test]
    fn each_cycle_is_reported_once_from_its_smallest_node() {
        let cycles = find_cycles(&graph(&[
            ("b", "c"),
            ("c", "a"),
            ("a", "b"),
            ("x", "y"),
            ("y", "x"),
            ("c", "x"),
        ]));
        assert_eq!(cycles, vec![vec!["a", "b", "c"], vec!["x", "y"]]);
    }
}
