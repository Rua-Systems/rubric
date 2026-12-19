//! A small fuzzy matcher for quick open: the query's characters must appear
//! in order; matches at word starts, in the file name and in a row score
//! higher. The best placement of the query is found, not the leftmost one, so
//! `app` finds `src/App.tsx` even when the folder name `react-app` comes first.

/// Points for a gap between two matched characters, at most this many.
const MAX_GAP_PENALTY: usize = 5;

/// Scores `candidate` (a relative path with `/`) against `query`. `None` when
/// it does not match. Higher is better.
pub fn score(query: &str, candidate: &str) -> Option<i64> {
	let query: Vec<char> = query
		.chars()
		.filter(|c| !c.is_whitespace())
		.flat_map(char::to_lowercase)
		.collect();
	if query.is_empty() {
		return Some(-(candidate.chars().count() as i64));
	}
	let chars: Vec<char> = candidate.chars().collect();
	let lower: Vec<char> = chars
		.iter()
		.map(|c| c.to_lowercase().next().unwrap_or(*c))
		.collect();
	let len = chars.len();
	if query.len() > len {
		return None;
	}
	let name_start = chars
		.iter()
		.rposition(|c| *c == '/')
		.map(|index| index + 1)
		.unwrap_or(0);
	let points_at = |index: usize| -> i64 {
		let mut points = 1;
		let at_word_start = index == 0
			|| matches!(chars[index - 1], '/' | '_' | '-' | '.' | ' ')
			|| (chars[index].is_uppercase() && chars[index - 1].is_lowercase());
		if at_word_start {
			points += 8;
		}
		if index >= name_start {
			points += 4;
		}
		points
	};

	// best[j]: the best score of the query so far with its last character at j.
	let mut best: Vec<Option<i64>> = (0..len)
		.map(|j| (lower[j] == query[0]).then(|| points_at(j)))
		.collect();
	for wanted in &query[1..] {
		let mut next = vec![None; len];
		// The best of best[..=j - 1 - MAX_GAP_PENALTY], for long gaps.
		let mut far: Option<i64> = None;
		for j in 0..len {
			if j > MAX_GAP_PENALTY {
				far = far.max(best[j - 1 - MAX_GAP_PENALTY]);
			}
			if lower[j] != *wanted {
				continue;
			}
			let mut from = far.map(|score| score - MAX_GAP_PENALTY as i64);
			let window = j.saturating_sub(MAX_GAP_PENALTY);
			for (k, score) in best.iter().enumerate().take(j).skip(window) {
				if let Some(score) = *score {
					let gap = j - k - 1;
					let step = if gap == 0 { 6 } else { -(gap as i64) };
					from = from.max(Some(score + step));
				}
			}
			next[j] = from.map(|score| score + points_at(j));
		}
		best = next;
	}
	let total = best.into_iter().flatten().max()?;
	// Shorter paths win ties.
	Some(total * 1000 - len as i64)
}

/// Indices of the best `limit` candidates, best first.
pub fn rank<'a>(
	query: &str,
	candidates: impl IntoIterator<Item = &'a str>,
	limit: usize,
) -> Vec<usize> {
	let mut scored: Vec<(i64, usize)> = candidates
		.into_iter()
		.enumerate()
		.filter_map(|(index, candidate)| score(query, candidate).map(|score| (score, index)))
		.collect();
	scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
	scored.truncate(limit);
	scored.into_iter().map(|(_, index)| index).collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn order_matters_and_case_does_not() {
		assert!(score("mr", "src/main.rs").is_some());
		assert!(score("MAIN", "src/main.rs").is_some());
		assert!(score("rm", "src/main.rs").is_some());
		assert!(score("zz", "src/main.rs").is_none());
		assert!(score("şehir", "veri/Şehir.json").is_some());
	}

	#[test]
	fn file_names_and_word_starts_rank_first() {
		let files = [
			"src/components/user/profile.ts",
			"src/app.ts",
			"docs/application-notes.md",
			"src/application.ts",
		];
		let ranked = rank("app", files.iter().copied(), 10);
		assert_eq!(files[ranked[0]], "src/app.ts");
		let ranked = rank("prof", files.iter().copied(), 10);
		assert_eq!(files[ranked[0]], "src/components/user/profile.ts");
		// An empty query keeps every file, shortest path first.
		let ranked = rank("", files.iter().copied(), 10);
		assert_eq!(ranked.len(), files.len());
		assert_eq!(files[ranked[0]], "src/app.ts");
	}

	#[test]
	fn the_best_placement_wins_over_the_leftmost() {
		let files = [
			"node-api/package.json",
			"react-app/package.json",
			"react-app/src/App.tsx",
			"angular-app/src/app/app.component.ts",
		];
		let ranked = rank("app", files.iter().copied(), 10);
		assert_eq!(files[ranked[0]], "react-app/src/App.tsx");
		assert_eq!(files[ranked[1]], "angular-app/src/app/app.component.ts");
		let ranked = rank("appcomp", files.iter().copied(), 10);
		assert_eq!(files[ranked[0]], "angular-app/src/app/app.component.ts");
		assert_eq!(ranked.len(), 1);
		let ranked = rank("pkg", files.iter().copied(), 10);
		assert_eq!(ranked.len(), 2);
	}
}
