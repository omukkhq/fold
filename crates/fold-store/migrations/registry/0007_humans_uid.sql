-- The unix uid of the peer that made the human on a shared project socket. NULL for a human made any other way: by the owner's socket, a stored fold name or a web token. A shared socket accepts a peer only as the human its own uid made.
ALTER TABLE humans ADD COLUMN uid INTEGER;
