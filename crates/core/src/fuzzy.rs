//! A small fuzzy matcher for quick open: the query's characters must appear
//! in order; matches at word starts, in the file name and in a row score
//! higher.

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
	let name_start = chars
		.iter()
		.rposition(|c| *c == '/')
		.map(|index| index + 1)
		.unwrap_or(0);

	let mut total = 0i64;
	let mut position = 0usize;
	let mut previous: Option<usize> = None;
	for wanted in &query {
		let found = (position..lower.len()).find(|&index| lower[index] == *wanted)?;
		let mut points = 1;
		let at_word_start = found == 0
			|| matches!(chars[found - 1], '/' | '_' | '-' | '.' | ' ')
			|| (chars[found].is_uppercase() && chars[found - 1].is_lowercase());
		if at_word_start {
			points += 8;
		}
		if found >= name_start {
			points += 4;
		}
		if previous.is_some_and(|previous| previous + 1 == found) {
			points += 6;
		}
		if let Some(previous) = previous {
			points -= ((found - previous - 1) as i64).min(5);
		}
		total += points;
		previous = Some(found);
		position = found + 1;
	}
	// Shorter paths win ties.
	Some(total * 1000 - chars.len() as i64)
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
}
