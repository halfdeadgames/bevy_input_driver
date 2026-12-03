//! "Did you mean" help for a script name that does not exist.

/// The number of single-character edits (insert, delete, replace) that turn `first` into
/// `second`.
pub fn edit_distance(first: &str, second: &str) -> usize {
    let second_characters: Vec<char> = second.chars().collect();
    let mut previous: Vec<usize> = (0..=second_characters.len()).collect();
    for (row, first_character) in first.chars().enumerate() {
        let mut current = vec![row + 1];
        for (column, second_character) in second_characters.iter().enumerate() {
            let replace = previous[column] + usize::from(first_character != *second_character);
            let insert = current[column] + 1;
            let delete = previous[column + 1] + 1;
            current.push(replace.min(insert).min(delete));
        }
        previous = current;
    }
    previous[second_characters.len()]
}

/// The most likely matches for `name`, closest first, at most three.
pub fn close_names<'a>(name: &str, candidates: &'a [String]) -> Vec<&'a str> {
    let limit = (name.chars().count() / 3).max(2);
    let mut close: Vec<(usize, &str)> = candidates
        .iter()
        .map(|candidate| (edit_distance(name, candidate), candidate.as_str()))
        .filter(|(distance, candidate)| {
            *distance <= limit
                || (!name.is_empty() && (candidate.contains(name) || name.contains(candidate)))
        })
        .collect();
    close.sort();
    close
        .into_iter()
        .take(3)
        .map(|(_, candidate)| candidate)
        .collect()
}

/// A sentence that names the unknown script and what exists instead.
pub fn unknown_script_message(name: &str, folder: &str, candidates: &[String]) -> String {
    let close = close_names(name, candidates);
    let hint = if close.is_empty() {
        format!("the scripts are: {}", candidates.join(", "))
    } else {
        let quoted: Vec<String> = close
            .iter()
            .map(|candidate| format!("\"{candidate}\""))
            .collect();
        format!("did you mean {}?", quoted.join(" or "))
    };
    format!("there is no script named \"{name}\" in {folder}; {hint}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn edit_distance_counts_single_edits() {
        assert_eq!(edit_distance("", ""), 0);
        assert_eq!(edit_distance("abc", "abc"), 0);
        assert_eq!(edit_distance("abc", "abd"), 1);
        assert_eq!(edit_distance("abc", "ab"), 1);
        assert_eq!(edit_distance("", "abc"), 3);
        assert_eq!(edit_distance("kitten", "sitting"), 3);
    }

    #[test]
    fn a_typo_finds_the_closest_script_first() {
        let candidates = names(&["01_main_menu", "02_inventory", "03_save_load"]);
        assert_eq!(close_names("02_inventroy", &candidates), ["02_inventory"]);
        assert_eq!(close_names("inventory", &candidates), ["02_inventory"]);
    }

    #[test]
    fn a_far_name_has_no_close_match() {
        let candidates = names(&["01_main_menu", "02_inventory"]);
        assert!(close_names("zzzzzz", &candidates).is_empty());
    }

    #[test]
    fn the_message_names_the_value_and_the_hint() {
        let candidates = names(&["01_main_menu", "02_inventory"]);
        let message = unknown_script_message("02_inventroy", "tests/drive", &candidates);
        assert_eq!(
            message,
            "there is no script named \"02_inventroy\" in tests/drive; did you mean \
             \"02_inventory\"?"
        );
        let message = unknown_script_message("zzzzzz", "tests/drive", &candidates);
        assert!(
            message.ends_with("the scripts are: 01_main_menu, 02_inventory"),
            "{message}"
        );
    }
}
