# SVSS 1.0 scores

Every CodoSEO check with its SVSS base score, most severe first. The spec is [svss.md](svss.md). This file is generated: run `SVSS_BLESS=1 cargo test -p codoseo-geo --test svss` after changing a vector.

| Score | Band | Area | Check | ID | Vector |
|---|---|---|---|---|---|
| 9.8 | Critical | SEO | Page returns a 5xx error | `http_5xx` | `SVSS:1.0/IX:B/AI:B/CR:H/UX:H/EV:D/IN:U` |
| 9.8 | Critical | SEO | Redirect loop or too many redirects | `redirect_loop` | `SVSS:1.0/IX:B/AI:B/CR:H/UX:H/EV:D/IN:U` |
| 9.7 | Critical | GEO | robots.txt cannot be read | `robots_unavailable` | `SVSS:1.0/IX:B/AI:B/CR:H/EV:D/IN:U` |
| 9.7 | Critical | SEO | Must-work page doesn't answer 200 or isn't indexable | `must_work_failed` | `SVSS:1.0/IX:B/AI:B/CR:L/UX:H/EV:D/IN:U` |
| 9.7 | Critical | SEO | robots.txt blocks the whole site | `robots_blocks_site` | `SVSS:1.0/IX:B/AI:B/CR:H/EV:D/IN:U` |
| 8.8 | High | SEO | Page could not be fetched | `fetch_failed` | `SVSS:1.0/IX:B/AI:B/CR:H/UX:H/EV:O/IN:U` |
| 7.9 | High | GEO | A fetch as an AI bot is blocked, challenged or diverted | `fetch_blocked` | `SVSS:1.0/IX:D/AI:B/CR:H/EV:O/IN:U` |
| 7.3 | High | SEO | Page is an empty app shell until JavaScript runs | `render_empty_shell` | `SVSS:1.0/IX:L/AI:B/RK:L/CR:L/EV:O/IN:U` |
| 7.2 | High | SEO | Page is indexed differently from the policy | `policy_index_mismatch` | `SVSS:1.0/IX:B/EV:O/IN:U` |
| 7.0 | High | GEO | AI search bots the owner wants are blocked | `bots_blocked` | `SVSS:1.0/AI:B/EV:D/IN:U` |
| 7.0 | High | GEO | Title is missing (as the SEO check) | `title_missing` | `SVSS:1.0/AI:L/RK:H/UX:H/EV:D/IN:U` |
| 7.0 | High | SEO | Title is missing | `title_missing` | `SVSS:1.0/AI:L/RK:H/UX:H/EV:D/IN:U` |
| 6.8 | Medium | GEO | Important pages are empty without JavaScript | `content_missing` | `SVSS:1.0/IX:L/AI:B/EV:O/IN:U` |
| 6.8 | Medium | SEO | Page returns a 4xx error | `http_4xx` | `SVSS:1.0/IX:B/AI:B/CR:L/UX:H/EV:D/IN:M` |
| 6.4 | Medium | SEO | Page is blocked by robots.txt | `blocked_by_robots` | `SVSS:1.0/IX:B/AI:D/CR:H/EV:D/IN:M` |
| 6.2 | Medium | SEO | An address of the home page doesn't lead to the site | `home_variant_broken` | `SVSS:1.0/IX:D/CR:L/UX:H/EV:D/IN:U` |
| 5.8 | Medium | SEO | Page content duplicates another page | `content_duplicate` | `SVSS:1.0/IX:D/AI:L/RK:L/CR:L/EV:D/IN:U` |
| 5.8 | Medium | SEO | Paginated page is canonicalised to the first page | `pagination_canonical_to_first` | `SVSS:1.0/IX:D/CR:H/EV:D/IN:U` |
| 5.8 | Medium | SEO | Internal search results page can be indexed | `url_internal_search` | `SVSS:1.0/IX:D/CR:H/EV:D/IN:U` |
| 5.7 | Medium | SEO | Page is set to max-snippet:0 | `max_snippet_zero` | `SVSS:1.0/AI:B/UX:H/EV:D/IN:M` |
| 5.7 | Medium | SEO | Page is set to nosnippet | `nosnippet` | `SVSS:1.0/AI:B/UX:H/EV:D/IN:M` |
| 5.6 | Medium | SEO | Robots meta tag changes once JavaScript runs | `render_robots_changed` | `SVSS:1.0/IX:B/EV:D/IN:M` |
| 5.6 | Medium | SEO | Page's unavailable_after date has passed | `unavailable_after_past` | `SVSS:1.0/IX:B/EV:D/IN:M` |
| 5.4 | Medium | SEO | Page has no internal links pointing to it | `orphan` | `SVSS:1.0/IX:D/RK:H/CR:H/EV:D/IN:M` |
| 5.2 | Medium | GEO | Page markup takes pages out of AI answers | `answers_restricted` | `SVSS:1.0/AI:B/UX:L/EV:D/IN:M` |
| 5.1 | Medium | SEO | Title is used on other pages | `title_duplicate` | `SVSS:1.0/RK:H/UX:L/EV:D/IN:U` |
| 5.1 | Medium | SEO | Title is outside the page head | `title_outside_head` | `SVSS:1.0/RK:H/UX:L/EV:D/IN:U` |
| 4.5 | Medium | SEO | Page has a broken image | `broken_images` | `SVSS:1.0/RK:L/UX:H/EV:D/IN:U` |
| 4.5 | Medium | SEO | Page loads a broken script or stylesheet | `broken_resources` | `SVSS:1.0/IX:L/UX:H/EV:D/IN:U` |
| 4.5 | Medium | SEO | Canonical URL does not return 200 | `canonical_to_non_200` | `SVSS:1.0/IX:D/RK:L/EV:D/IN:U` |
| 4.5 | Medium | SEO | Page is served over HTTP | `not_https` | `SVSS:1.0/RK:L/UX:H/EV:D/IN:U` |
| 4.5 | Medium | SEO | Most of the text appears only after JavaScript runs | `render_content_js_only` | `SVSS:1.0/IX:L/AI:D/RK:L/EV:O/IN:U` |
| 4.5 | Medium | SEO | Internal links appear only after JavaScript runs | `render_links_js_only` | `SVSS:1.0/AI:L/CR:H/EV:D/IN:U` |
| 4.5 | Medium | SEO | robots.txt blocks scripts or styles the page needs | `render_resources_blocked` | `SVSS:1.0/IX:D/RK:L/EV:D/IN:U` |
| 4.2 | Medium | SEO | Hreflang points to a page that is broken, redirected or not indexable | `hreflang_to_broken` | `SVSS:1.0/IX:D/CR:L/EV:D/IN:U` |
| 4.2 | Medium | SEO | Page is in the sitemap but noindex | `sitemap_noindex` | `SVSS:1.0/IX:D/CR:L/EV:D/IN:U` |
| 4.1 | Medium | SEO | Page doesn't use the policy's preferred address | `policy_address` | `SVSS:1.0/IX:D/RK:L/EV:O/IN:U` |
| 3.8 | Low | SEO | Canonical points to a page with its own canonical elsewhere | `canonical_chain` | `SVSS:1.0/IX:D/CR:L/EV:O/IN:U` |
| 3.8 | Low | SEO | Page links to a broken URL | `links_to_broken` | `SVSS:1.0/CR:L/UX:H/EV:O/IN:U` |
| 3.8 | Low | SEO | URL with an ignored parameter doesn't canonicalise to the clean URL | `policy_param_canonical` | `SVSS:1.0/IX:D/CR:L/EV:O/IN:U` |
| 3.8 | Low | SEO | Internal URL has tracking parameters | `url_tracking_parameters` | `SVSS:1.0/IX:D/CR:L/EV:O/IN:U` |
| 3.5 | Low | GEO | JSON-LD does not parse (as the SEO check) | `jsonld_invalid` | `SVSS:1.0/UX:H/EV:D/IN:U` |
| 3.5 | Low | GEO | No sitemap, or sitemap URLs that don't answer 200 | `sitemap` | `SVSS:1.0/CR:H/EV:D/IN:U` |
| 3.5 | Low | SEO | Page has canonical tags that point to different URLs | `canonical_conflicting` | `SVSS:1.0/IX:D/EV:D/IN:U` |
| 3.5 | Low | SEO | HTTP header and HTML name different canonicals | `canonical_header_mismatch` | `SVSS:1.0/IX:D/EV:D/IN:U` |
| 3.5 | Low | SEO | Page has more than one canonical tag | `canonical_multiple` | `SVSS:1.0/IX:D/EV:D/IN:U` |
| 3.5 | Low | SEO | Canonical tag is outside the page head | `canonical_outside_head` | `SVSS:1.0/IX:D/EV:D/IN:U` |
| 3.5 | Low | SEO | Hreflang lists one language for two URLs | `hreflang_duplicate` | `SVSS:1.0/IX:D/EV:D/IN:U` |
| 3.5 | Low | SEO | Hreflang has an invalid language or region code | `hreflang_invalid_code` | `SVSS:1.0/IX:D/EV:D/IN:U` |
| 3.5 | Low | SEO | Hreflang has no entry for the page itself | `hreflang_missing_self` | `SVSS:1.0/IX:D/EV:D/IN:U` |
| 3.5 | Low | SEO | Hreflang target doesn't link back | `hreflang_no_return` | `SVSS:1.0/IX:D/EV:D/IN:U` |
| 3.5 | Low | SEO | Images are missing alt text | `images_missing_alt` | `SVSS:1.0/AI:L/RK:L/UX:L/EV:D/IN:U` |
| 3.5 | Low | SEO | Form sends what is typed into it over plain HTTP | `insecure_form` | `SVSS:1.0/UX:H/EV:D/IN:U` |
| 3.5 | Low | SEO | JSON-LD does not parse | `jsonld_invalid` | `SVSS:1.0/UX:H/EV:D/IN:U` |
| 3.5 | Low | SEO | HTTPS page loads HTTP resources | `mixed_content` | `SVSS:1.0/UX:H/EV:D/IN:U` |
| 3.5 | Low | SEO | Canonical changes once JavaScript runs | `render_canonical_changed` | `SVSS:1.0/IX:D/EV:D/IN:U` |
| 3.5 | Low | SEO | Rich result markup is missing a required property | `rich_result_missing_required` | `SVSS:1.0/UX:H/EV:D/IN:U` |
| 3.5 | Low | SEO | Robots meta tag and X-Robots-Tag header disagree | `robots_conflict` | `SVSS:1.0/IX:D/EV:D/IN:U` |
| 3.5 | Low | SEO | Robots meta tag is outside the page head | `robots_meta_outside_head` | `SVSS:1.0/IX:D/EV:D/IN:U` |
| 3.5 | Low | SEO | Page is in the sitemap but not 200 | `sitemap_non_200` | `SVSS:1.0/CR:H/EV:D/IN:U` |
| 3.2 | Low | SEO | Canonical URL has a # fragment | `canonical_fragment` | `SVSS:1.0/IX:D/EV:O/IN:U` |
| 3.2 | Low | SEO | Hreflang target uses a different language for itself | `hreflang_return_code_mismatch` | `SVSS:1.0/IX:D/EV:O/IN:U` |
| 3.2 | Low | SEO | Page redirects with a meta refresh | `meta_refresh_redirect` | `SVSS:1.0/IX:L/CR:L/UX:L/EV:D/IN:U` |
| 3.2 | Low | SEO | Redirect chain has 2 or more hops | `redirect_chain` | `SVSS:1.0/AI:L/CR:L/UX:L/EV:D/IN:U` |
| 3.2 | Low | SEO | Response took over 1 second | `slow_response` | `SVSS:1.0/RK:L/CR:L/UX:L/EV:D/IN:U` |
| 3.2 | Low | SEO | URL repeats part of its path | `url_repeated_path` | `SVSS:1.0/CR:H/EV:O/IN:U` |
| 3.0 | Low | SEO | Page is set to noindex | `noindex` | `SVSS:1.0/IX:B/AI:L/EV:D/IN:D` |
| 3.0 | Low | SEO | Page is in the sitemap but canonicalised | `sitemap_canonicalised` | `SVSS:1.0/IX:D/CR:L/EV:D/IN:M` |
| 2.7 | Low | SEO | Indexable URL has query parameters | `url_parameters` | `SVSS:1.0/IX:D/CR:L/EV:O/IN:M` |
| 2.5 | Low | SEO | H1 heading is missing | `h1_missing` | `SVSS:1.0/AI:L/RK:L/EV:O/IN:U` |
| 2.5 | Low | SEO | Page content is nearly the same as another page | `near_duplicate` | `SVSS:1.0/IX:L/AI:L/RK:L/EV:O/IN:M` |
| 2.4 | Low | A11y | Link has no text a screen reader can read | `a11y_link_unnamed` | `SVSS:1.0/RK:L/UX:L/EV:D/IN:U` |
| 2.4 | Low | GEO | Meta description is missing (as the SEO check) | `description_missing` | `SVSS:1.0/AI:L/UX:L/EV:D/IN:U` |
| 2.4 | Low | SEO | Meta description is missing | `description_missing` | `SVSS:1.0/AI:L/UX:L/EV:D/IN:U` |
| 2.4 | Low | SEO | Site has no sitemap | `sitemap_missing` | `SVSS:1.0/AI:L/CR:L/EV:D/IN:U` |
| 2.3 | Low | SEO | Page reloads itself with a meta refresh | `meta_refresh` | `SVSS:1.0/UX:H/EV:O/IN:M` |
| 2.2 | Low | SEO | Page has nofollow internal links | `nofollow_internal_links` | `SVSS:1.0/RK:L/CR:L/EV:O/IN:U` |
| 2.2 | Low | SEO | Structured data can't be read as written | `structured_data_unreadable` | `SVSS:1.0/AI:L/UX:L/EV:O/IN:U` |
| 1.8 | Low | SEO | URL has spaces | `url_spaces` | `SVSS:1.0/CR:L/UX:L/EV:O/IN:U` |
| 1.5 | Low | SEO | Page is more than 3 clicks from the homepage | `deep_page` | `SVSS:1.0/RK:L/CR:L/EV:O/IN:M` |
| 1.5 | Low | SEO | Kept out by robots.txt only, so search engines can still index it | `policy_keep_out_partial` | `SVSS:1.0/IX:L/EV:D/IN:U` |
| 1.5 | Low | SEO | URL has underscores | `url_underscores` | `SVSS:1.0/RK:L/EV:D/IN:U` |
| 1.4 | Low | GEO | Bots the owner wants kept out still get in | `bots_not_blocked` | `SVSS:1.0/AI:L/EV:O/IN:U` |
| 1.4 | Low | SEO | Canonical URL is missing | `canonical_missing` | `SVSS:1.0/IX:L/EV:O/IN:U` |
| 1.4 | Low | SEO | Page has no internal links out | `no_internal_outlinks` | `SVSS:1.0/CR:L/UX:L/EV:P/IN:U` |
| 1.4 | Low | SEO | Page has under 200 words | `thin_content` | `SVSS:1.0/AI:L/RK:L/EV:P/IN:M` |
| 1.4 | Low | SEO | Page has more than one title | `title_multiple` | `SVSS:1.0/RK:L/EV:O/IN:U` |
| 1.3 | Low | SEO | Page points to a different canonical URL | `canonicalised` | `SVSS:1.0/IX:D/EV:D/IN:D` |
| 1.1 | Low | SEO | H1 is used on other pages | `h1_duplicate` | `SVSS:1.0/RK:L/EV:P/IN:U` |
| 1.1 | Low | SEO | Page has the same H2 headings as another page | `h2_duplicate` | `SVSS:1.0/RK:L/EV:P/IN:U` |
| 1.1 | Low | SEO | Page is set to noarchive | `noarchive` | `SVSS:1.0/AI:D/EV:D/IN:D` |
| 1.1 | Low | SEO | Title is under 30 characters | `title_too_short` | `SVSS:1.0/RK:L/EV:P/IN:U` |
| 1.0 | Low | SEO | Canonical URL is relative | `canonical_relative` | `SVSS:1.0/IX:L/EV:O/IN:M` |
| 1.0 | Low | SEO | Meta description is used on other pages | `description_duplicate` | `SVSS:1.0/UX:L/EV:D/IN:U` |
| 1.0 | Low | SEO | Meta description is outside the page head | `description_outside_head` | `SVSS:1.0/UX:L/EV:D/IN:U` |
| 1.0 | Low | SEO | Open Graph title or image is missing | `og_missing` | `SVSS:1.0/UX:L/EV:D/IN:U` |
| 1.0 | Low | SEO | Title changes once JavaScript runs | `render_title_changed` | `SVSS:1.0/RK:L/EV:O/IN:M` |
| 1.0 | Low | SEO | Rich result markup is missing a recommended property | `rich_result_missing_recommended` | `SVSS:1.0/UX:L/EV:D/IN:U` |
| 0.9 | Low | A11y | Viewport stops visitors from zooming | `a11y_zoom_disabled` | `SVSS:1.0/UX:L/EV:O/IN:U` |
| 0.9 | Low | SEO | Page has more than one meta description | `description_multiple` | `SVSS:1.0/UX:L/EV:O/IN:U` |
| 0.9 | Low | SEO | Meta description is over 985 pixels wide | `description_too_wide` | `SVSS:1.0/UX:L/EV:O/IN:U` |
| 0.9 | Low | SEO | Page links to a redirecting URL | `links_to_redirect` | `SVSS:1.0/CR:L/EV:O/IN:U` |
| 0.9 | Low | SEO | Page is set to nofollow | `nofollow_page` | `SVSS:1.0/RK:L/CR:L/EV:D/IN:D` |
| 0.9 | Low | SEO | Open Graph image is relative or not HTTPS | `og_image_insecure` | `SVSS:1.0/UX:L/EV:O/IN:U` |
| 0.9 | Low | SEO | Structured data uses a type Schema.org doesn't have | `schema_type_unknown` | `SVSS:1.0/UX:L/EV:O/IN:U` |
| 0.9 | Low | SEO | Title is over 561 pixels wide | `title_too_wide` | `SVSS:1.0/UX:L/EV:O/IN:U` |
| 0.9 | Low | SEO | X (Twitter) card type is not valid | `twitter_card_invalid` | `SVSS:1.0/UX:L/EV:O/IN:U` |
| 0.8 | Low | GEO | No Content-Signal line in robots.txt | `content_signals` | `SVSS:1.0/AI:L/EV:P/IN:M` |
| 0.8 | Low | GEO | No llms.txt | `llms_txt` | `SVSS:1.0/AI:L/EV:P/IN:M` |
| 0.8 | Low | GEO | Home page has no Markdown version | `markdown_negotiation` | `SVSS:1.0/AI:L/EV:P/IN:M` |
| 0.8 | Low | SEO | H2 heading is missing | `h2_missing` | `SVSS:1.0/RK:L/EV:P/IN:M` |
| 0.8 | Low | SEO | Hreflang language differs from the page's html lang | `hreflang_lang_mismatch` | `SVSS:1.0/IX:L/EV:P/IN:M` |
| 0.8 | Low | SEO | H1 changes once JavaScript runs | `render_h1_changed` | `SVSS:1.0/RK:L/EV:P/IN:M` |
| 0.7 | Low | A11y | Button has no text a screen reader can read | `a11y_button_unnamed` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | A11y | Label or ARIA reference points at a repeated id | `a11y_duplicate_id_ref` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | A11y | Form field has no label | `a11y_field_unlabelled` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | A11y | Iframe has no title | `a11y_iframe_untitled` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | A11y | Page language is not set | `a11y_lang_missing` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | A11y | ARIA role is not a valid role | `a11y_role_invalid` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | A11y | Element has a tabindex above 0 | `a11y_tabindex_positive` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | SEO | Meta description is over 160 characters | `description_too_long` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | SEO | Meta description is under 70 characters | `description_too_short` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | SEO | H1 is over 70 characters | `h1_too_long` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | SEO | H2 is over 70 characters | `h2_too_long` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | SEO | Headings skip a level or come before the H1 | `headings_out_of_order` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | SEO | Hreflang has no x-default entry | `hreflang_x_default_missing` | `SVSS:1.0/UX:L/EV:D/IN:M` |
| 0.7 | Low | SEO | Page links to a broken page on another site | `links_to_broken_external` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | SEO | Indexable page is not in the sitemap | `not_in_sitemap` | `SVSS:1.0/CR:L/EV:D/IN:M` |
| 0.7 | Low | SEO | Page repeats an Open Graph tag | `og_duplicate` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | SEO | Open Graph url, type or description is missing | `og_incomplete` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | SEO | Open Graph URL differs from the canonical | `og_url_mismatch` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | SEO | Page has more than one rel next or rel prev | `pagination_multiple` | `SVSS:1.0/CR:L/EV:P/IN:U` |
| 0.7 | Low | SEO | Rel next or prev points to a broken or noindex page | `pagination_to_broken` | `SVSS:1.0/CR:L/EV:P/IN:U` |
| 0.7 | Low | SEO | Page uses protocol-relative addresses (//) | `protocol_relative_urls` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | SEO | URL redirects to another URL | `redirected` | `SVSS:1.0/CR:L/UX:L/EV:D/IN:D` |
| 0.7 | Low | SEO | Structured data uses a property its type doesn't have | `schema_property_unknown` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | SEO | Title is over 60 characters | `title_too_long` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | SEO | URL has non-ASCII characters | `url_non_ascii` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | SEO | URL has repeated slashes | `url_repeated_slashes` | `SVSS:1.0/CR:L/EV:P/IN:U` |
| 0.7 | Low | SEO | URL is over 115 characters | `url_too_long` | `SVSS:1.0/UX:L/EV:P/IN:U` |
| 0.7 | Low | SEO | URL has uppercase letters | `url_uppercase` | `SVSS:1.0/CR:L/EV:P/IN:U` |
| 0.5 | Low | SEO | X (Twitter) card tag is missing | `twitter_card_missing` | `SVSS:1.0/UX:L/EV:P/IN:M` |
| 0.4 | Low | SEO | Page has more than one H1 | `h1_multiple` | `SVSS:1.0/RK:L/EV:P/IN:D` |
| 0.4 | Low | SEO | Title is the same as the H1 | `title_same_as_h1` | `SVSS:1.0/RK:L/EV:P/IN:D` |
| 0.0 | None | SEO | Page has no X-Content-Type-Options: nosniff header | `content_type_options_missing` | `SVSS:1.0/EV:P/IN:U` |
| 0.0 | None | SEO | Page has no Content-Security-Policy | `csp_missing` | `SVSS:1.0/EV:P/IN:U` |
| 0.0 | None | SEO | Page has no X-Frame-Options header | `frame_options_missing` | `SVSS:1.0/EV:P/IN:U` |
| 0.0 | None | SEO | HTTPS page has no Strict-Transport-Security header | `hsts_missing` | `SVSS:1.0/EV:P/IN:U` |
| 0.0 | None | SEO | Page has no Referrer-Policy | `referrer_policy_missing` | `SVSS:1.0/EV:P/IN:U` |
| 0.0 | None | SEO | Link opens another site in a new tab without noopener | `unsafe_cross_origin_links` | `SVSS:1.0/EV:D/IN:U` |
