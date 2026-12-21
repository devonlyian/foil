use super::{EFFECT_TYPES, EffectCollection, EffectKey, Effects, Entry, RECENT_LIMIT};
use foil_audio::au::{ComponentDescription, ComponentInfo};
use gpui_kit::{SharedString, TestAppContext};

fn component(kind: u32, subtype: u32, maker: u32, version: u32, name: &str) -> Entry {
    Entry::from(ComponentInfo {
        description: ComponentDescription::new(kind, subtype, maker),
        name: name.into(),
        manufacturer_name: format!("Maker {maker}"),
        version,
        stereo: true,
    })
}

#[gpui_kit::test]
fn effect_filters_intersect_search_and_collection_with_or_within_each_facet(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        let [effect, music] = EFFECT_TYPES;
        let mut effects = Effects::new(cx);
        effects.install_catalog(vec![
            component(effect, 1, 1, 1, "Echo"),
            component(music, 2, 2, 1, "Echo Plus"),
            component(effect, 3, 3, 1, "Other Echo"),
            component(effect, 4, 1, 1, "Compressor"),
        ]);
        effects.types.extend([effect, music]);
        effects.vendors.extend([1, 2]);
        let matched = |effects: &Effects| {
            effects
                .entries
                .iter()
                .filter(|entry| effects.matches(entry, "echo"))
                .map(|entry| entry.name.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(matched(&effects), ["Echo", "Echo Plus"]);
        effects.types.remove(&music);
        assert_eq!(matched(&effects), ["Echo"]);
        effects.types.clear();
        effects.collection = EffectCollection::Favorites;
        effects
            .favorites
            .extend([effects.entries[1].key, effects.entries[2].key]);
        assert_eq!(matched(&effects), ["Echo Plus"]);
        effects.vendors.clear();
        assert_eq!(matched(&effects), ["Echo Plus", "Other Echo"]);
    });
}

#[gpui_kit::test]
fn catalog_replacement_forgets_missing_facets_and_does_not_transfer_versioned_membership(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        let [effect, music] = EFFECT_TYPES;
        let old = component(effect, 1, 1, 1, "Echo");
        let retained = component(effect, 2, 1, 1, "Echo 2");
        let removed = component(music, 3, 2, 1, "Tape");
        let removed_key = removed.key;
        let retain_key = retained.key;
        let version = component(effect, 1, 1, 2, "Echo");
        let version_key = version.key;
        let mut effects = Effects::new(cx);
        effects.favorites.extend([old.key, retain_key, removed_key]);
        for key in [old.key, retain_key, removed_key] {
            effects.remember_insertion(key);
        }
        effects.install_catalog(vec![old, removed, retained]);
        effects.types.extend([effect, music]);
        effects.vendors.extend([1, 2]);
        effects.install_catalog(vec![version, component(effect, 2, 1, 1, "Echo 2")]);
        assert_eq!(effects.types.into_iter().collect::<Vec<_>>(), [effect]);
        assert_eq!(effects.vendors.into_iter().collect::<Vec<_>>(), [1]);
        assert_eq!(effects.vendor_options, [(1, SharedString::from("Maker 1"))]);
        assert_eq!(effects.type_options, [effect]);
        assert!(!effects.favorites.contains(&version_key));
        assert_eq!(
            effects.favorites.into_iter().collect::<Vec<_>>(),
            [retain_key]
        );
        assert_eq!(effects.recent.into_iter().collect::<Vec<_>>(), [retain_key]);
    });
}

#[gpui_kit::test]
fn recent_insertions_move_to_the_front_without_duplicates_and_evict_the_oldest(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        let mut effects = Effects::new(cx);
        let keys = (0..=(RECENT_LIMIT as u32))
            .map(|subtype| EffectKey(ComponentDescription::new(EFFECT_TYPES[0], subtype, 1), 1))
            .collect::<Vec<_>>();
        for &key in &keys {
            effects.remember_insertion(key);
        }
        effects.remember_insertion(keys[4]);
        let expected = std::iter::once(keys[4])
            .chain(
                keys[1..]
                    .iter()
                    .rev()
                    .copied()
                    .filter(|key| *key != keys[4]),
            )
            .collect::<Vec<_>>();
        assert_eq!(effects.recent.into_iter().collect::<Vec<_>>(), expected);
    });
}
