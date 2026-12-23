use super::{EffectCollection, EffectType, Effects, Entry, Found, RECENT_LIMIT};
use foil_audio::plugin::{self, PluginInfo};
use foil_project::session::{
    effects::BuiltInEffect,
    routing::{AuKey, PluginKey},
};
use gpui_kit::{SharedString, TestAppContext};

const COMPONENT_TYPES: [u32; 2] = [u32::from_be_bytes(*b"aufx"), u32::from_be_bytes(*b"aumf")];

fn component(kind: u32, subtype: u32, maker: u32, version: u32, name: &str) -> Entry {
    Entry::from(PluginInfo {
        key: PluginKey::AudioUnit {
            component: AuKey::new(kind, subtype, maker),
            version,
        },
        name: name.into(),
        maker: format!("Maker {maker}"),
        stereo: true,
    })
}

#[gpui_kit::test]
fn effect_filters_intersect_search_and_collection_with_or_within_each_facet(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        let [effect, music] = COMPONENT_TYPES;
        let mut effects = Effects::new(cx);
        effects.install_catalog(vec![
            component(effect, 1, 1, 1, "Echo"),
            component(music, 2, 2, 1, "Echo Plus"),
            component(effect, 3, 3, 1, "Other Echo"),
            component(effect, 4, 1, 1, "Compressor"),
        ]);
        effects.types.extend(EffectType::ALL);
        effects
            .vendors
            .extend(["maker 1", "maker 2"].map(SharedString::from));
        let matched = |effects: &Effects| {
            effects
                .entries
                .iter()
                .filter(|entry| effects.matches(entry, "echo"))
                .map(|entry| entry.name.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(matched(&effects), ["Echo", "Echo Plus"]);
        effects.types.remove(&EffectType::Music);
        assert_eq!(matched(&effects), ["Echo"]);
        effects.types.clear();
        effects.collection = EffectCollection::Favorites;
        let installed = BuiltInEffect::ALL.len();
        effects.favorites.extend([
            effects.entries[installed + 1].key.clone(),
            effects.entries[installed + 2].key.clone(),
        ]);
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
        let [effect, music] = COMPONENT_TYPES;
        let old = component(effect, 1, 1, 1, "Echo");
        let retained = component(effect, 2, 1, 1, "Echo 2");
        let removed = component(music, 3, 2, 1, "Tape");
        let removed_key = removed.key.clone();
        let retain_key = retained.key.clone();
        let version = component(effect, 1, 1, 2, "Echo");
        let version_key = version.key.clone();
        let mut effects = Effects::new(cx);
        for key in [&old.key, &retain_key, &removed_key] {
            effects.favorites.insert(key.clone());
            effects.remember_insertion(key.clone());
        }
        effects.install_catalog(vec![old, removed, retained]);
        effects.types.extend(EffectType::ALL);
        effects
            .vendors
            .extend(["maker 1", "maker 2"].map(SharedString::from));
        effects.install_catalog(vec![version, component(effect, 2, 1, 1, "Echo 2")]);
        assert!(effects.types.into_iter().eq([EffectType::Audio]));
        assert!(effects.vendors.into_iter().eq(["maker 1"]));
        assert_eq!(
            effects.vendor_options,
            [
                ("foil".into(), "Foil".into()),
                ("maker 1".into(), "Maker 1".into())
            ]
        );
        assert_eq!(effects.type_options, [EffectType::Audio]);
        assert!(!effects.favorites.contains(&version_key));
        assert_eq!(
            effects.favorites.into_iter().collect::<Vec<_>>(),
            std::slice::from_ref(&retain_key)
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
            .map(|subtype| component(COMPONENT_TYPES[0], subtype, 1, 1, "Effect").key)
            .collect::<Vec<_>>();
        for key in &keys {
            effects.remember_insertion(key.clone());
        }
        effects.remember_insertion(keys[4].clone());
        let expected = std::iter::once(keys[4].clone())
            .chain(
                keys[1..]
                    .iter()
                    .rev()
                    .filter(|key| **key != keys[4])
                    .cloned(),
            )
            .collect::<Vec<_>>();
        assert_eq!(effects.recent.into_iter().collect::<Vec<_>>(), expected);
    });
}

fn clap(id: &str, maker: &str) -> PluginInfo {
    PluginInfo {
        key: PluginKey::Clap {
            id: id.into(),
            version: "1.0".into(),
            instrument: false,
        },
        name: id.into(),
        maker: maker.into(),
        stereo: true,
    }
}

#[gpui_kit::test]
fn a_failed_audio_unit_list_keeps_the_units_already_shown(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let mut effects = Effects::new(cx);
        let unit = component(COMPONENT_TYPES[0], 1, 1, 1, "Echo").into_info();
        let names = |effects: &Effects| {
            effects
                .entries
                .iter()
                .map(|entry| entry.name.to_string())
                .collect::<Vec<_>>()
        };
        // Foil's own effects are listed ahead of the installed ones.
        let listed = |installed: &[&str]| {
            BuiltInEffect::ALL
                .iter()
                .map(|effect| effect.name())
                .chain(installed.iter().copied())
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&effects), listed(&[]));
        effects.install_search(Found {
            plugins: vec![unit, clap("Gone", "Maker 1")],
            problems: Vec::new(),
            au_error: None,
        });
        assert!(effects.formats_mixed);
        // One maker, whatever the format and the spelling.
        effects.install_search(Found {
            plugins: vec![clap("Delay", " MAKER 1 ")],
            problems: Vec::new(),
            au_error: Some(plugin::Error::Timeout),
        });
        assert_eq!(names(&effects), listed(&["Delay", "Echo"]));
        // Foil and the one maker.
        assert_eq!(effects.vendor_options.len(), 2);
        assert!(effects.scan_error.is_some());

        effects.install_search(Found {
            plugins: vec![clap("Delay", "Maker 1")],
            problems: Vec::new(),
            au_error: None,
        });
        assert_eq!(names(&effects), listed(&["Delay"]));
        // Foil's own effects are not a second format.
        assert!(!effects.formats_mixed && effects.scan_error.is_none());
    });
}
