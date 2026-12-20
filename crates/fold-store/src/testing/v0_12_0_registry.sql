-- A host registry as fold v0.12.0 leaves it, at its last schema (registry migration 0007): two projects, one of them removed, humans with and without a uid, web tokens, one revoked, a sign-in link and web sessions from a token and from a link.
INSERT INTO projects (id, slug, name, root, created_at, last_used_at, removed_at) VALUES
    (1, 'shop', 'shop', '/home/dev/shop', 1765800000000, 1765818000000, NULL),
    (2, 'old-site', 'old-site', '/home/dev/old-site', 1765800000000, 1765803000000, 1765803600000);
INSERT INTO humans (id, name, created_at, uid) VALUES (1, 'dev', 1765800000000, 1000), (2, 'ana', 1765800300000, NULL);
INSERT INTO web_tokens (id, number, token_hash, human_id, label, created_at, last_used_at, revoked_at) VALUES
    (1, 1, X'3f08aace122ee2368432c1ca23a049bc640bafbf00fdf33a52429f38ba12dbf9', 1, 'laptop', 1765800600000, 1765817400000, NULL),
    (2, 2, X'0f6bffa9661cb5dd2f3f7b2929f33061f58a7ba7fdd689530b1a306f8ed8f3ec', 2, NULL, 1765800660000, NULL, 1765801200000);
INSERT INTO sign_in_links (id, link_hash, human_id, created_at, expires_at) VALUES
    (1, X'8e9fa224f488a601af1b14e867eb6bf8496025b1bb5c0a78d1b94d3c7122efec', 1, 1765817940000, 1765818240000);
INSERT INTO web_sessions (id, session_hash, token_id, human_id, created_at, last_used_at, expires_at) VALUES
    (1, X'84097828fc31a8c8d29210df48901a85de7fd013f686b17be77d1be29cb7a98b', 1, 1, 1765800720000, 1765817400000, 1767010320000),
    (2, X'5d9061408048c12d053925aed45333a142997f26a2cd1e0c4a87678c53a1e3ae', NULL, 1, 1765806000000, 1765816800000, 1767015600000);
