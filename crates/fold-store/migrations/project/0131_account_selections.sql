-- Each account selection a person saved for a provider, with the selection it replaced, so Settings can name the previous login for Switch back and measure each agent's move from the time of the selection. A hand edit of the config writes no row.
CREATE TABLE account_selections (
    id INTEGER PRIMARY KEY CHECK (id > 0),
    provider TEXT NOT NULL CONSTRAINT account_selections_provider CHECK (
        length(provider) BETWEEN 1 AND 64 AND provider GLOB '[a-z0-9]*'
        AND provider NOT GLOB '*[^a-z0-9._-]*'
    ),
    -- NULL when the replaced selection was no account name, such as a token written into the config by hand.
    old_account TEXT CONSTRAINT account_selections_old CHECK (
        old_account IS NULL OR (length(old_account) BETWEEN 1 AND 32
        AND old_account GLOB '[a-z0-9]*' AND old_account NOT GLOB '*[^a-z0-9_-]*'
        AND old_account <> 'system-default')
    ),
    new_account TEXT NOT NULL CONSTRAINT account_selections_new CHECK (
        length(new_account) BETWEEN 1 AND 32
        AND new_account GLOB '[a-z0-9]*' AND new_account NOT GLOB '*[^a-z0-9_-]*'
        AND new_account <> 'system-default'
    ),
    actor TEXT NOT NULL CHECK (length(actor) BETWEEN 1 AND 128),
    selected_at INTEGER NOT NULL CHECK (selected_at BETWEEN -62167219200000 AND 253402300799999),
    CONSTRAINT account_selections_change CHECK (old_account IS NOT new_account)
) STRICT;

CREATE INDEX account_selections_provider ON account_selections (provider, id);

CREATE TRIGGER account_selections_no_update BEFORE UPDATE ON account_selections
BEGIN
    SELECT RAISE(ABORT, 'account_selections is append-only');
END;

CREATE TRIGGER account_selections_no_delete BEFORE DELETE ON account_selections
BEGIN
    SELECT RAISE(ABORT, 'account_selections is append-only');
END;
