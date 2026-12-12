//! Shared illustration preferences. A tag hit only stops this workflow.
pub const RULES: [(&str, &str, &str); 8] = [
    ("futa", "Futa", "Futanari, only when explicit evidence supports this classification. Do not infer anatomy from clothing."),
    ("furry", "Furry", "Anthropomorphic animal character with animal face or body. Human-faced girls with ears, tails, horns or wings alone are allowed."),
    ("comic", "漫画与分镜", "A comic including single-panel comics, manga, four-panel strips and storyboards. Text, watermark or monochrome alone is insufficient."),
    ("render", "3D", "A 3D render or CGI scene. A digitally painted 2D illustration is allowed."),
    ("realism", "写实与照片", "Photography, live action, photorealistic or realistic style. Detailed painterly anime is allowed."),
    ("male", "纯男或男男", "All human subjects male or a male-male romantic pairing. Ordinary mixed groups are allowed."),
    ("unfinished", "完成度不足", "Unfinished artwork, rough draft, construction lines or incomplete rendering. Finished monochrome, line art and minimalist styles are allowed."),
    ("grotesque", "猎奇与血腥", "Grotesque shock imagery, gore or body horror. A dark palette alone is insufficient."),
];

pub type Flags = [bool; RULES.len()];
pub const ALL: Flags = [true; RULES.len()];

pub fn tag_hits(tags: &str) -> Flags {
    let mut hits = [false; RULES.len()];
    let (mut male, mut female, mut solo) = (false, false, false);
    for tag in tags.split_whitespace() {
        match tag.to_ascii_lowercase().as_str() {
            "futa" | "futanari" => hits[0] = true,
            "furry" | "anthro" => hits[1] = true,
            "comic" | "4koma" | "manga_page" | "comic_strip" | "storyboard" | "1koma" => {
                hits[2] = true
            }
            "3d" | "3dcg" | "3d_render" => hits[3] = true,
            "realistic" | "photorealistic" | "photo" | "photograph" => hits[4] = true,
            "male_focus_only" | "yaoi" | "boys_love" | "male_only" => hits[5] = true,
            "unfinished" | "wip" | "work_in_progress" | "rough_sketch" => hits[6] = true,
            "guro" | "gore" | "body_horror" | "grotesque" | "ryona" => hits[7] = true,
            "1boy" | "2boys" | "3boys" | "4boys" | "5boys" | "6+boys" | "multiple_boys" => {
                male = true
            }
            "1girl" | "2girls" | "3girls" | "4girls" | "5girls" | "6+girls" | "multiple_girls"
            | "female_focus" => female = true,
            "solo" => solo = true,
            _ => {}
        }
    }
    // Missing gender tags alone cannot establish a male-only group.
    hits[5] |= solo && male && !female;
    hits
}

pub fn local_reason(hits: Flags, enabled: Flags) -> Option<&'static str> {
    RULES
        .iter()
        .enumerate()
        .find(|(i, _)| hits[*i] && enabled[*i])
        .map(|(_, r)| r.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_source_tags_only() {
        for tags in [
            "comic",
            "4koma",
            "3D",
            "realistic",
            "photo",
            "solo 1boy",
            "yaoi",
            "guro",
            "furry",
            "futanari",
            "unfinished",
        ] {
            assert!(local_reason(tag_hits(tags), ALL).is_some(), "{tags}");
        }
        for tags in [
            "1girl animal_ears fox_tail blue_archive school_uniform",
            "male_focus 2boys 1girl",
            "lineart monochrome text watermark",
            "comic_market furry_ears",
            "2boys",
        ] {
            assert_eq!(local_reason(tag_hits(tags), ALL), None, "{tags}");
        }
        assert_eq!(local_reason(tag_hits("comic"), [false; RULES.len()]), None);
    }
}
