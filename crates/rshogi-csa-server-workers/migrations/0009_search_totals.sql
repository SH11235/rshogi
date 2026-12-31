CREATE TABLE search_totals (
    conditions TEXT PRIMARY KEY NOT NULL,
    games INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TRIGGER search_totals_after_insert
AFTER INSERT ON games_search_index
BEGIN
    DELETE FROM search_totals;
END;

CREATE TRIGGER search_totals_after_delete
AFTER DELETE ON games_search_index
BEGIN
    DELETE FROM search_totals;
END;

CREATE TRIGGER search_totals_after_update
AFTER UPDATE OF sente_name, gote_name, ended_at_ms, result_kind, source, event ON games_search_index
WHEN OLD.sente_name IS NOT NEW.sente_name
    OR OLD.gote_name IS NOT NEW.gote_name
    OR OLD.ended_at_ms IS NOT NEW.ended_at_ms
    OR OLD.result_kind IS NOT NEW.result_kind
    OR OLD.source IS NOT NEW.source
    OR OLD.event IS NOT NEW.event
BEGIN
    DELETE FROM search_totals;
END;
