// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: telling identical devices apart. Two cards of one model have one description, so
//! from the second on each gets its number in front, as Windows does: `2- USB Audio Device`.

use std::collections::HashMap;
use std::hash::Hash;

/// `description` with the number of the `index`th of its kind in front; the first keeps it.
pub fn numbered(description: &str, index: usize) -> String {
    if index == 0 {
        description.to_owned()
    } else {
        format!("{}- {description}", index + 1)
    }
}

/// The position of each item among the items with the same description, in the order of
/// their keys; equal keys fall back to the order of the ids, so the result does not depend
/// on the order the items came in.
pub fn positions<'a, Id, Key>(
    items: impl IntoIterator<Item = (Id, &'a str, Key)>,
) -> HashMap<Id, usize>
where
    Id: Copy + Eq + Hash + Ord,
    Key: Ord,
{
    let mut groups: HashMap<&str, Vec<(Key, Id)>> = HashMap::new();
    for (id, description, key) in items {
        groups.entry(description).or_default().push((key, id));
    }

    let mut positions = HashMap::new();
    for mut group in groups.into_values() {
        group.sort();
        for (index, (_, id)) in group.into_iter().enumerate() {
            positions.insert(id, index);
        }
    }
    positions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_keeps_its_description() {
        assert_eq!(numbered("USB Audio Device", 0), "USB Audio Device");
        assert_eq!(numbered("USB Audio Device", 1), "2- USB Audio Device");
        assert_eq!(numbered("USB Audio Device", 2), "3- USB Audio Device");
    }

    #[test]
    fn identical_descriptions_are_numbered_in_key_order() {
        let found = positions([
            (12, "Loopback", (5, "alsa_card.platform-snd_aloop.1")),
            (10, "Built-in Audio", (0, "alsa_card.pci-0000_00_05.0")),
            (11, "Loopback", (4, "alsa_card.platform-snd_aloop.0")),
        ]);
        assert_eq!(found[&10], 0);
        assert_eq!(found[&11], 0);
        assert_eq!(found[&12], 1);
    }

    #[test]
    fn the_order_they_came_in_does_not_matter() {
        let one = positions([(1, "Twin", (7, "b")), (2, "Twin", (3, "a"))]);
        let two = positions([(2, "Twin", (3, "a")), (1, "Twin", (7, "b"))]);
        assert_eq!(one, two);
        assert_eq!(one[&2], 0);
        assert_eq!(one[&1], 1);
    }

    #[test]
    fn equal_keys_fall_back_to_the_ids() {
        let found = positions([(9, "Twin", ()), (4, "Twin", ())]);
        assert_eq!(found[&4], 0);
        assert_eq!(found[&9], 1);
    }
}
