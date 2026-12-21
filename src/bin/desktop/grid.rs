use ps5_captures::Capture;

#[derive(Clone, Copy, PartialEq, Default)]
pub enum Filter {
    #[default]
    All,
    Screenshots,
    Videos,
}
impl Filter {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Screenshots => "Screenshots",
            Self::Videos => "Videos",
        }
    }
}

#[derive(Default)]
pub struct Grid {
    pub rows: Vec<Row>,
    pub filter: Filter,
    pub query: String,
    pub width: usize,
    pub count: usize,
    pub selected: Option<usize>,
}
pub struct Row {
    pub indices: Vec<usize>,
    pub heading: Option<(String, usize)>,
}

impl Grid {
    pub fn columns(&self) -> usize {
        (self.width.saturating_sub(30) / 258).max(1)
    }
    pub fn tile_width(&self) -> f32 {
        ((self.width as f32 - 30.) / self.columns() as f32 - 18.).max(1.)
    }
    pub fn cache_capacity(&self, height: f32) -> usize {
        // Cover the viewport, both 360px prefetch margins and partial rows.
        let row_height = self.tile_width().max(1.) * 9. / 16. + 55.;
        let rows = ((height + 720.) / row_height).ceil() as usize + 2;
        (rows * self.columns()).max(128)
    }
    pub fn regroup(&mut self, entries: &[Capture]) {
        let visible: Vec<_> = entries
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                (self.filter == Filter::All || (self.filter == Filter::Videos) == c.video())
                    && c.matches(&self.query)
            })
            .map(|(i, _)| i)
            .collect();
        if self.selected.is_some_and(|s| !visible.contains(&s)) {
            self.selected = None
        }
        self.count = visible.len();
        self.rows.clear();
        let month = |i: usize| {
            entries[i]
                .date
                .map(|d| d.format("%B %Y").to_string())
                .unwrap_or_else(|| "Undated".into())
        };
        for group in visible.chunk_by(|a, b| month(*a) == month(*b)) {
            for (n, row) in group.chunks(self.columns()).enumerate() {
                self.rows.push(Row {
                    indices: row.to_vec(),
                    heading: (n == 0).then(|| (month(row[0]), group.len())),
                });
            }
        }
    }
    pub fn navigate(&mut self, key: &str) -> Option<usize> {
        let current = self.rows.iter().enumerate().find_map(|(r, row)| {
            row.indices
                .iter()
                .position(|i| Some(*i) == self.selected)
                .map(|c| (r, c))
        });
        let (mut r, mut c) = current.unwrap_or_default();
        if current.is_some() {
            let row = &self.rows[r].indices;
            match key {
                "left" if c == 0 && r > 0 => {
                    r -= 1;
                    c = self.rows[r].indices.len() - 1
                }
                "left" => c = c.saturating_sub(1),
                "right" if c + 1 == row.len() && r + 1 < self.rows.len() => {
                    r += 1;
                    c = 0
                }
                "right" => c += 1,
                "up" => r = r.saturating_sub(1),
                "down" if r + 1 < self.rows.len() => r += 1,
                _ => {}
            }
        }
        let row = &self.rows.get(r)?.indices;
        self.selected = Some(row[c.min(row.len() - 1)]);
        Some(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cache_includes_prefetched_rows_on_a_large_display() {
        let g = Grid {
            width: 3840,
            ..Default::default()
        };
        assert!(g.cache_capacity(2160.) >= g.columns() * 15);
        assert_eq!(
            Grid {
                width: 1140,
                ..Default::default()
            }
            .cache_capacity(760.),
            128
        );
    }
    #[test]
    fn short_month_rows_clamp_and_wrap() {
        let mut g = Grid::default();
        for row in [vec![0, 1, 2], vec![3], vec![4, 5]] {
            g.rows.push(Row {
                indices: row,
                heading: None,
            });
        }
        g.selected = Some(2);
        for (key, next) in [
            ("down", 3),
            ("right", 4),
            ("right", 5),
            ("up", 3),
            ("left", 2),
            ("up", 2),
        ] {
            g.navigate(key);
            assert_eq!(g.selected, Some(next));
        }
    }
}
