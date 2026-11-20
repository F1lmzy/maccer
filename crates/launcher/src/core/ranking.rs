use nucleo_matcher::{
    Config, Matcher,
    pattern::{CaseMatching, Normalization, Pattern},
};

use crate::core::{Item, UsageStats};

pub(crate) fn rank(
    items: &mut [Item],
    query: &str,
    priorities: &std::collections::HashMap<String, i32>,
    usage: &std::collections::HashMap<(String, String), UsageStats>,
    pre_ranked: &std::collections::HashSet<String>,
) {
    // A whitespace-only pattern has no atoms, so nucleo scores every haystack
    // 0 without touching a matcher; the slab and the parse are skipped. A
    // batch of purely pre-ranked items needs neither either.
    let needs_pattern = !query.trim().is_empty();
    let pattern = needs_pattern.then(|| Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart));
    let mut matcher_storage: Option<Matcher> = None;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let mut haystack = String::new();
    let mut chars = Vec::new();
    for item in items.iter_mut() {
        let priority = f64::from(*priorities.get(&item.provider.0).unwrap_or(&0));
        // Indexed backends such as fsearch already applied typo tolerance,
        // location priors and frecency-like signals. Re-scoring title+keywords
        // with nucleo would discard that ordering; only the provider-level
        // priority offset still applies.
        if pre_ranked.contains(&item.provider.0) {
            item.score += priority;
            continue;
        }
        // Same bytes as format!("{} {}", title, keywords.join(" ")) built
        // into one reused buffer: the trailing space is load-bearing.
        haystack.clear();
        haystack.push_str(&item.title);
        haystack.push(' ');
        for (position, keyword) in item.keywords.iter().enumerate() {
            if position > 0 {
                haystack.push(' ');
            }
            haystack.push_str(keyword);
        }
        let score = if let Some(pattern) = &pattern {
            if matcher_storage.is_none() {
                matcher_storage = Some(Matcher::new(Config::DEFAULT));
            }
            let matcher = matcher_storage
                .as_mut()
                .expect("matcher is built when a pattern exists");
            pattern
                .score(
                    nucleo_matcher::Utf32Str::new(&haystack, &mut chars),
                    matcher,
                )
                .unwrap_or(0) as f64
        } else {
            0.0
        };
        let stats = usage.get(&(item.provider.0.clone(), item.id.0.clone()));
        let uses = stats.map_or(0, |stats| stats.count);
        item.score += score
            + priority
            + (uses as f64).ln_1p()
            + stats
                .and_then(|stats| stats.last_used)
                .map_or(0.0, |timestamp| {
                    let age_days = now.saturating_sub(timestamp).max(0) as f64 / 86_400.0;
                    1.0 / (1.0 + age_days / 30.0)
                });
    }
    // Sort without the exact flag, then promote exact titles stably to the
    // front. A stable sort followed by a stable partition equals sorting with
    // exactness first, and this shape case-folds each title once instead of
    // twice per comparison.
    let exact_query = query.trim().to_lowercase();
    items.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.provider.0.cmp(&b.provider.0))
            .then_with(|| a.id.0.cmp(&b.id.0))
    });
    let mut frontier = 0;
    let mut scan = 0;
    while scan < items.len() {
        if !exact_query.is_empty()
            && items[scan].title.trim().to_lowercase() == exact_query
        {
            items[frontier..=scan].rotate_right(1);
            frontier += 1;
        }
        scan += 1;
    }
}
