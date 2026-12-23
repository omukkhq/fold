-- The first time a Stop hook kept the recipient's turn going for the message, which the hook reports once it gave its reason to the session: a later stop is not kept going for it again while it stays unacknowledged. NULL while no stop named it.
ALTER TABLE message_recipients ADD COLUMN stop_named_at INTEGER;
