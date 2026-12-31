CREATE TABLE player_name_counts (
    name TEXT PRIMARY KEY NOT NULL,
    games INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TRIGGER player_name_counts_after_insert
AFTER INSERT ON games_search_index
BEGIN
    INSERT INTO player_name_counts (name, games) VALUES (NEW.sente_name, 1)
        ON CONFLICT (name) DO UPDATE SET games = games + 1;
    INSERT INTO player_name_counts (name, games) VALUES (NEW.gote_name, 1)
        ON CONFLICT (name) DO UPDATE SET games = games + 1;
END;

CREATE TRIGGER player_name_counts_after_delete
AFTER DELETE ON games_search_index
BEGIN
    UPDATE player_name_counts SET games = games - 1 WHERE name = OLD.sente_name;
    UPDATE player_name_counts SET games = games - 1 WHERE name = OLD.gote_name;
    DELETE FROM player_name_counts WHERE name IN (OLD.sente_name, OLD.gote_name) AND games <= 0;
END;

CREATE TRIGGER player_name_counts_after_update
AFTER UPDATE OF sente_name, gote_name ON games_search_index
WHEN OLD.sente_name IS NOT NEW.sente_name OR OLD.gote_name IS NOT NEW.gote_name
BEGIN
    UPDATE player_name_counts SET games = games - 1 WHERE name = OLD.sente_name;
    UPDATE player_name_counts SET games = games - 1 WHERE name = OLD.gote_name;
    DELETE FROM player_name_counts WHERE name IN (OLD.sente_name, OLD.gote_name) AND games <= 0;
    INSERT INTO player_name_counts (name, games) VALUES (NEW.sente_name, 1)
        ON CONFLICT (name) DO UPDATE SET games = games + 1;
    INSERT INTO player_name_counts (name, games) VALUES (NEW.gote_name, 1)
        ON CONFLICT (name) DO UPDATE SET games = games + 1;
END;

INSERT OR REPLACE INTO player_name_counts (name, games)
    SELECT name, COUNT(*) FROM (
        SELECT sente_name AS name FROM games_search_index
        UNION ALL
        SELECT gote_name FROM games_search_index
    ) GROUP BY name;

CREATE INDEX games_search_index_sente_name ON games_search_index (sente_name);
CREATE INDEX games_search_index_gote_name ON games_search_index (gote_name);
CREATE INDEX games_search_index_source_ended_at_ms
    ON games_search_index (source, ended_at_ms DESC);
CREATE INDEX games_search_index_source_result_kind_ended_at_ms
    ON games_search_index (source, result_kind, ended_at_ms DESC);
CREATE INDEX games_search_index_result_kind_ended_at_ms
    ON games_search_index (result_kind, ended_at_ms DESC);
CREATE INDEX games_search_index_event_ended_at_ms
    ON games_search_index (event, ended_at_ms DESC) WHERE event IS NOT NULL;
DROP INDEX games_search_index_event_source;
