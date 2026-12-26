use eframe::egui::{Pos2, Rect};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitDir {
    /// Left | Right
    Horizontal,
    /// Top / Bottom
    Vertical,
}

#[derive(Clone, Debug)]
pub enum PaneNode {
    Leaf(u64),
    Split {
        id: u64,
        dir: SplitDir,
        ratio: f32,
        first: Box<PaneNode>,
        second: Box<PaneNode>,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct DividerInfo {
    pub split_id: u64,
    pub dir: SplitDir,
    pub rect: Rect,
    pub container: Rect,
}

impl PaneNode {
    pub fn split_leaf(
        &mut self,
        target_pane: u64,
        new_pane: u64,
        split_id: u64,
        dir: SplitDir,
    ) -> bool {
        match self {
            PaneNode::Leaf(id) if *id == target_pane => {
                let first = Box::new(PaneNode::Leaf(*id));
                let second = Box::new(PaneNode::Leaf(new_pane));
                *self = PaneNode::Split {
                    id: split_id,
                    dir,
                    ratio: 0.5,
                    first,
                    second,
                };
                true
            }
            PaneNode::Leaf(_) => false,
            PaneNode::Split { first, second, .. } => {
                first.split_leaf(target_pane, new_pane, split_id, dir)
                    || second.split_leaf(target_pane, new_pane, split_id, dir)
            }
        }
    }

    /// Removes `target_pane` from the tree.
    /// Returns `Some(replacement)` if the node itself was replaced or removed (`None` means whole tree is now empty).
    pub fn remove_leaf(self, target_pane: u64) -> Option<PaneNode> {
        match self {
            PaneNode::Leaf(id) => {
                if id == target_pane {
                    None
                } else {
                    Some(PaneNode::Leaf(id))
                }
            }
            PaneNode::Split {
                id,
                dir,
                ratio,
                first,
                second,
            } => {
                let first_res = first.remove_leaf(target_pane);
                let second_res = second.remove_leaf(target_pane);
                match (first_res, second_res) {
                    (None, None) => None,
                    (Some(only), None) | (None, Some(only)) => Some(only),
                    (Some(f), Some(s)) => Some(PaneNode::Split {
                        id,
                        dir,
                        ratio,
                        first: Box::new(f),
                        second: Box::new(s),
                    }),
                }
            }
        }
    }

    pub fn set_ratio(&mut self, split_id: u64, new_ratio: f32) -> bool {
        if !new_ratio.is_finite() {
            return false;
        }
        match self {
            PaneNode::Leaf(_) => false,
            PaneNode::Split {
                id,
                ratio,
                first,
                second,
                ..
            } => {
                if *id == split_id {
                    *ratio = new_ratio.clamp(0.15, 0.85);
                    true
                } else {
                    first.set_ratio(split_id, new_ratio) || second.set_ratio(split_id, new_ratio)
                }
            }
        }
    }

    pub fn first_leaf(&self) -> u64 {
        match self {
            PaneNode::Leaf(id) => *id,
            PaneNode::Split { first, .. } => first.first_leaf(),
        }
    }

    pub fn leaf_count(&self) -> usize {
        match self {
            PaneNode::Leaf(_) => 1,
            PaneNode::Split { first, second, .. } => first.leaf_count() + second.leaf_count(),
        }
    }

    pub fn compute_rects(
        &self,
        rect: Rect,
        divider_thickness: f32,
        leaves: &mut Vec<(u64, Rect)>,
        dividers: &mut Vec<DividerInfo>,
    ) {
        match self {
            PaneNode::Leaf(id) => {
                leaves.push((*id, rect));
            }
            PaneNode::Split {
                id,
                dir,
                ratio,
                first,
                second,
            } => {
                let half = divider_thickness * 0.5;
                // Guard geometry against corrupt/non-finite ratios from any source.
                let ratio = if ratio.is_finite() {
                    ratio.clamp(0.0, 1.0)
                } else {
                    0.5
                };
                match dir {
                    SplitDir::Horizontal => {
                        let split_x = rect.min.x + rect.width() * ratio;
                        let r1 = Rect::from_min_max(
                            rect.min,
                            Pos2::new((split_x - half).max(rect.min.x), rect.max.y),
                        );
                        let r2 = Rect::from_min_max(
                            Pos2::new((split_x + half).min(rect.max.x), rect.min.y),
                            rect.max,
                        );
                        let div = Rect::from_min_max(
                            Pos2::new(split_x - half, rect.min.y),
                            Pos2::new(split_x + half, rect.max.y),
                        );
                        dividers.push(DividerInfo {
                            split_id: *id,
                            dir: *dir,
                            rect: div,
                            container: rect,
                        });
                        first.compute_rects(r1, divider_thickness, leaves, dividers);
                        second.compute_rects(r2, divider_thickness, leaves, dividers);
                    }
                    SplitDir::Vertical => {
                        let split_y = rect.min.y + rect.height() * ratio;
                        let r1 = Rect::from_min_max(
                            rect.min,
                            Pos2::new(rect.max.x, (split_y - half).max(rect.min.y)),
                        );
                        let r2 = Rect::from_min_max(
                            Pos2::new(rect.min.x, (split_y + half).min(rect.max.y)),
                            rect.max,
                        );
                        let div = Rect::from_min_max(
                            Pos2::new(rect.min.x, split_y - half),
                            Pos2::new(rect.max.x, split_y + half),
                        );
                        dividers.push(DividerInfo {
                            split_id: *id,
                            dir: *dir,
                            rect: div,
                            container: rect,
                        });
                        first.compute_rects(r1, divider_thickness, leaves, dividers);
                        second.compute_rects(r2, divider_thickness, leaves, dividers);
                    }
                }
            }
        }
    }
}

/// Find the closest neighbor pane in the given direction `(dx, dy)` where `dx/dy` is `-1`, `0`, or `1`.
pub fn find_neighbor(leaves: &[(u64, Rect)], active_id: u64, dx: i8, dy: i8) -> Option<u64> {
    let active_rect = leaves.iter().find(|(id, _)| *id == active_id)?.1;
    let ac = active_rect.center();

    let mut best: Option<(u64, f32)> = None;
    for &(id, rect) in leaves {
        if id == active_id {
            continue;
        }
        let c = rect.center();
        let in_dir = match (dx, dy) {
            (-1, 0) => c.x < ac.x - 1.0,
            (1, 0) => c.x > ac.x + 1.0,
            (0, -1) => c.y < ac.y - 1.0,
            (0, 1) => c.y > ac.y + 1.0,
            _ => false,
        };
        if !in_dir {
            continue;
        }
        // Favor panes aligned along the primary axis.
        let primary = if dx != 0 {
            (c.x - ac.x).abs()
        } else {
            (c.y - ac.y).abs()
        };
        let secondary = if dx != 0 {
            (c.y - ac.y).abs()
        } else {
            (c.x - ac.x).abs()
        };
        let score = primary + secondary * 2.5;
        if best.is_none_or(|(_, best_score)| score < best_score) {
            best = Some((id, score));
        }
    }
    best.map(|(id, _)| id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_and_remove_preserves_remaining_leaf() {
        let mut tree = PaneNode::Leaf(1);
        assert!(tree.split_leaf(1, 2, 100, SplitDir::Horizontal));
        assert_eq!(tree.leaf_count(), 2);
        assert!(tree.split_leaf(2, 3, 101, SplitDir::Vertical));
        assert_eq!(tree.leaf_count(), 3);

        let tree = tree.remove_leaf(2).expect("tree should remain");
        assert_eq!(tree.leaf_count(), 2);
        assert_eq!(tree.first_leaf(), 1);

        let tree = tree.remove_leaf(1).expect("tree should remain");
        assert_eq!(tree.leaf_count(), 1);
        assert_eq!(tree.first_leaf(), 3);

        assert!(tree.remove_leaf(3).is_none());
    }

    #[test]
    fn compute_rects_and_find_neighbor() {
        let mut tree = PaneNode::Leaf(1);
        tree.split_leaf(1, 2, 10, SplitDir::Horizontal);
        let mut leaves = Vec::new();
        let mut dividers = Vec::new();
        tree.compute_rects(
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1000.0, 600.0)),
            4.0,
            &mut leaves,
            &mut dividers,
        );
        assert_eq!(leaves.len(), 2);
        assert_eq!(dividers.len(), 1);
        assert_eq!(find_neighbor(&leaves, 1, 1, 0), Some(2));
        assert_eq!(find_neighbor(&leaves, 2, -1, 0), Some(1));
        assert_eq!(find_neighbor(&leaves, 1, -1, 0), None);
    }
}
