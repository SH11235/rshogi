CREATE TABLE event_tag_counts (
    event TEXT NOT NULL,
    source TEXT NOT NULL,
    games INTEGER NOT NULL,
    PRIMARY KEY (event, source)
) WITHOUT ROWID;

CREATE TRIGGER event_tag_counts_after_insert
AFTER INSERT ON games_search_index
WHEN NEW.event IS NOT NULL AND NEW.event <> ''
BEGIN
    INSERT INTO event_tag_counts (event, source, games) VALUES (NEW.event, NEW.source, 1)
        ON CONFLICT (event, source) DO UPDATE SET games = games + 1;
END;

CREATE TRIGGER event_tag_counts_after_delete
AFTER DELETE ON games_search_index
WHEN OLD.event IS NOT NULL AND OLD.event <> ''
BEGIN
    UPDATE event_tag_counts SET games = games - 1 WHERE event = OLD.event AND source = OLD.source;
    DELETE FROM event_tag_counts WHERE event = OLD.event AND source = OLD.source AND games <= 0;
END;

CREATE TRIGGER event_tag_counts_after_update
AFTER UPDATE OF event, source ON games_search_index
WHEN OLD.event IS NOT NEW.event OR OLD.source IS NOT NEW.source
BEGIN
    UPDATE event_tag_counts SET games = games - 1 WHERE event = OLD.event AND source = OLD.source;
    DELETE FROM event_tag_counts WHERE event = OLD.event AND source = OLD.source AND games <= 0;
    INSERT INTO event_tag_counts (event, source, games)
        SELECT NEW.event, NEW.source, 1 WHERE NEW.event IS NOT NULL AND NEW.event <> ''
        ON CONFLICT (event, source) DO UPDATE SET games = games + 1;
END;

INSERT OR REPLACE INTO event_tag_counts (event, source, games)
    SELECT event, source, COUNT(*) FROM games_search_index
    WHERE event IS NOT NULL AND event <> '' GROUP BY event, source;
