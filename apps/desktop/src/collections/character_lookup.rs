//! Navigate from a *known* variant to an existing base collection. This is a
//! read-only lookup of local identities, not a change to training tags or to
//! the set of media linked to any collection.
use crate::{app::BdmApp, model::Page};
use bdm_domain::{sources::SourceProvider, tags::TagRules};
use eframe::egui;
use std::collections::{BTreeMap, BTreeSet};

fn verified_roots(rules: &TagRules, input: &str) -> Result<BTreeSet<String>, &'static str> {
    let spelling = input
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("_")
        .to_lowercase();
    let key = rules.canonical(&spelling);
    if rules.categories.get(&key) != Some(&4) {
        return Ok(BTreeSet::new());
    }
    // The rule editor and training path already use this validator. A damaged
    // graph must not silently present a guessed ancestor as a verified one.
    rules.validate_characters()?;
    let rejected: BTreeSet<_> = rules
        .rejected_characters
        .iter()
        .map(|(b, v)| (rules.canonical(b), rules.canonical(v)))
        .collect();
    let mut parents = BTreeMap::<String, BTreeSet<String>>::new();
    for relation in rules.characters.iter().filter(|r| r.verified) {
        let edge = (
            rules.canonical(&relation.base),
            rules.canonical(&relation.variant),
        );
        if rules.categories.get(&edge.0) == Some(&4)
            && rules.categories.get(&edge.1) == Some(&4)
            && !rejected.contains(&edge)
        {
            parents.entry(edge.1).or_default().insert(edge.0);
        }
    }
    let mut pending = parents.get(&key).cloned().unwrap_or_default();
    let mut seen = BTreeSet::new();
    let mut roots = BTreeSet::new();
    while let Some(name) = pending.pop_first() {
        if !seen.insert(name.clone()) {
            continue;
        }
        if let Some(ancestors) = parents.get(&name) {
            pending.extend(ancestors.iter().cloned());
        } else {
            roots.insert(name);
        }
    }
    Ok(roots)
}

struct ParentDestination {
    base: String,
    records: Vec<(usize, String)>,
}

impl BdmApp {
    fn character_parent_destinations(&self) -> Result<Vec<ParentDestination>, &'static str> {
        let roots = verified_roots(&self.workflows.rules, &self.query)?;
        if roots.is_empty() {
            return Ok(Vec::new());
        }
        let mut matches: BTreeMap<_, Vec<_>> = roots.into_iter().map(|s| (s, vec![])).collect();
        // These rules describe Danbooru tags. The same literal text on another
        // provider is not authority to bind that provider's local identity.
        for record in &self.library.characters {
            if record.provider == SourceProvider::Danbooru {
                if let Some(records) = matches.get_mut(&self.workflows.rules.canonical(&record.tag))
                {
                    records.push((record.id, record.tag.clone()));
                }
            }
        }
        Ok(matches
            .into_iter()
            .map(|(base, records)| ParentDestination { base, records })
            .collect())
    }

    pub(crate) fn character_parent_lookup(&mut self, ui: &mut egui::Ui) {
        if self.prefs.page != Page::Character
            || self.collection_delete_mode
            || self.query.trim().is_empty()
        {
            return;
        }
        ui.menu_button("定位本体", |ui| {
            match self.character_parent_destinations() {
                Ok(items) if items.is_empty() => {
                    ui.label("没有这个 Tag 或别名的已确认本体。");
                }
                Err(message) => {
                    ui.label(message);
                }
                Ok(items) => {
                    ui.label("打开已有本体收藏（Danbooru）");
                    egui::ScrollArea::vertical()
                        .max_height(200.0)
                        .show(ui, |ui| {
                            for item in items {
                                if item.records.is_empty() {
                                    ui.label(format!("{} · 尚无本地收藏", item.base));
                                }
                                for (id, tag) in item.records {
                                    let label = if tag == item.base {
                                        tag
                                    } else {
                                        format!("{tag}（{}）", item.base)
                                    };
                                    if ui.button(label).clicked() {
                                        self.enter_collection_gallery(id);
                                        ui.close_menu();
                                    }
                                }
                            }
                        });
                }
            }
        })
        .response
        .on_hover_text("输入完整变体 Tag 或已知别名，可查找所属本体。不会更改训练标签或收藏成员。");
    }

    /// Same transition as clicking an ordinary collection card. Never expand
    /// a selection or destructive scope to all members of a character family.
    pub(crate) fn enter_collection_gallery(&mut self, id: usize) {
        if self.gallery {
            self.park_browse();
        } else {
            self.surface.list_position = Some((self.query.clone(), self.page_number));
        }
        self.gallery = true;
        self.context = Some(id);
        self.query.clear();
        self.selected_media.clear();
        self.review_filter = 0;
        self.source_filter = 0;
        self.minimum_only = false;
        self.page_number = 0;
        self.resume_browse();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdm_domain::catalog::{CollectionKind, SourceTag};
    use bdm_infrastructure::{catalog::SqliteCatalog, ingest::LocalImportSpec};
    use bdm_ports::CollectionRepository;

    fn tags() -> TagRules {
        let mut rules = TagRules::default();
        for name in [
            "base",
            "coat",
            "gown",
            "armor",
            "form",
            "pending",
            "other_base",
            "hat",
        ] {
            rules.categories.insert(name.into(), 4);
        }
        for variant in ["coat", "gown", "armor"] {
            assert!(rules.confirm_character_relation("base", variant).unwrap());
        }
        assert!(rules.confirm_character_relation("armor", "form").unwrap());
        assert!(rules.propose_character_implication("base", "pending"));
        rules.categories.insert("red_shirt".into(), 0);
        rules.aliases.insert("冬季礼服".into(), "gown".into());
        rules
    }

    #[test]
    fn confirmed_roots_are_exact_and_keep_multiple_parents_without_inferring_from_clothes() {
        let mut rules = tags();
        for tag in ["Coat", "gown", "armor", "form", "冬季礼服"] {
            assert_eq!(
                verified_roots(&rules, tag).unwrap(),
                BTreeSet::from(["base".into()])
            );
        }
        for tag in ["coa", "base", "pending", "red shirt", "hat"] {
            assert!(verified_roots(&rules, tag).unwrap().is_empty());
        }
        assert!(rules
            .confirm_character_relation("other_base", "form")
            .unwrap());
        assert_eq!(
            verified_roots(&rules, "form").unwrap(),
            BTreeSet::from(["base".into(), "other_base".into()])
        );
        assert!(rules.reject_character_relation("other_base", "form"));
        assert!(!rules.accept_character_implication("other_base", "form"));
        assert_eq!(
            verified_roots(&rules, "form").unwrap(),
            BTreeSet::from(["base".into()])
        );
        // A persisted disagreement fails closed even when an old confirmed row
        // survived a refusal. Do not resurrect it merely because its flag is set.
        rules
            .rejected_characters
            .insert(("base".into(), "冬季礼服".into()));
        assert!(verified_roots(&rules, "gown").unwrap().is_empty());
        let mut cycle = rules.characters[0].clone();
        std::mem::swap(&mut cycle.base, &mut cycle.variant);
        rules.characters.push(cycle);
        assert!(verified_roots(&rules, "coat").is_err());
    }

    #[test]
    fn desktop_alias_lookup_opens_persisted_base_gallery_without_cross_provider_scope() {
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("catalog.sqlite3");
        let mut repo = SqliteCatalog::open(&db).unwrap();
        let mut add = |provider| {
            repo.add(
                CollectionKind::Character,
                &SourceTag {
                    id: 27,
                    name: "base".into(),
                    category: 4,
                    post_count: 1,
                    provider,
                },
            )
            .unwrap()
            .record
            .id
        };
        let correct = add(SourceProvider::Danbooru);
        let homonym = add(SourceProvider::Gelbooru);
        assert_ne!(correct, homonym);
        let path = temp.path().join("sample.png");
        image::RgbImage::new(32, 32).save(&path).unwrap();
        let image = repo
            .import_local_file(
                &temp.path().join("managed"),
                &LocalImportSpec {
                    path: path.clone(),
                    collection_id: correct,
                    minimum_short_side: 1,
                    flatten_transparency: false,
                    keep: true,
                    artist: String::new(),
                    character: "base gown coat".into(),
                    general_tags: String::new(),
                    rating: "g".into(),
                },
            )
            .unwrap()
            .media;
        repo.save_tag_rules(&tags()).unwrap();
        drop(repo);

        let mut app = BdmApp::from_preferences(Default::default(), false, None);
        app.open_catalog(&db);
        app.navigate(Page::Character);
        app.query = "冬季礼服".into();
        // The real collections page, including its variant lookup affordance,
        // not a screenshot or standalone rendering of the new control.
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let page = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| app.collections_page(ui));
        });
        assert!(page.shapes.iter().any(|clipped| {
            matches!(&clipped.shape, egui::epaint::Shape::Text(text) if text.galley.text() == "定位本体")
        }));
        let roots = app.character_parent_destinations().unwrap();
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].base, "base");
        assert_eq!(roots[0].records, [(correct as usize, "base".into())]);
        app.enter_collection_gallery(roots[0].records[0].0);
        assert!(app.gallery);
        assert!(app.query.is_empty());
        assert_eq!(app.context, Some(correct as usize));
        assert_eq!(
            app.filtered_media()
                .into_iter()
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            [image.id as usize]
        );
        assert_eq!(
            app.scoped_gallery_ids(&BTreeSet::from([app.context.unwrap()]))
                .unwrap(),
            [image.id as usize]
        );
        assert!(app
            .scoped_gallery_ids(&BTreeSet::from([homonym as usize]))
            .unwrap()
            .is_empty());
        assert!(path.exists());
    }
}
