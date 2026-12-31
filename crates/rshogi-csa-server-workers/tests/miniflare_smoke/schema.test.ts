import { readFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { expect, test } from "vitest";

const root = new URL("../../", import.meta.url);
const file = (path: string) => readFileSync(new URL(path, root), "utf8");

test("GameRoom schema can be reapplied without losing existing moves or clock credits", () => {
  const schema = file("src/game_room.rs").match(/const SCHEMA_SQL: &str = r#"([\s\S]*?)"#;/)?.[1];
  expect(schema).toBeTruthy();
  const db = new DatabaseSync(":memory:");
  try {
    db.exec("CREATE TABLE moves (ply INTEGER PRIMARY KEY, color TEXT NOT NULL, line TEXT NOT NULL, at_ms INTEGER NOT NULL)");
    db.exec("INSERT INTO moves VALUES (1, '+', '+7776FU,T3', 1234)");
    db.exec(schema!);
    db.exec("INSERT INTO reconnect_clock_credits VALUES (1, 250)");
    db.exec(schema!);
    expect(db.prepare("SELECT * FROM moves").all()).toEqual([{ ply: 1, color: "+", line: "+7776FU,T3", at_ms: 1234 }]);
    expect(db.prepare("SELECT * FROM reconnect_clock_credits").all()).toEqual([{ ply: 1, credited_ms: 250 }]);
  } finally {
    db.close();
  }
});

test("D1 migrations retain old games and initialize the rating generation state", () => {
  const db = new DatabaseSync(":memory:");
  try {
    db.exec(file("migrations/0001_games_search_index.sql"));
    db.exec("INSERT INTO games_search_index VALUES ('g1', 'alice', 'bob', 1, 2, 'resignation', 'kifu', 1, 'WIN_BLACK', 'RESIGN', '{}')");
    for (const name of ["0002_games_index_backfill_state.sql", "0003_games_search_index_player_ids.sql", "0004_player_rating_materialization.sql"]) {
      db.exec(file(`migrations/${name}`));
    }
    expect(db.prepare("SELECT game_id, sente_name, black_player_id, white_player_id FROM games_search_index").all()).toEqual([
      { game_id: "g1", sente_name: "alice", black_player_id: null, white_player_id: null },
    ]);
    expect(db.prepare("SELECT active_generation, rebuild_required, data_revision FROM player_rating_state").all()).toEqual([
      { active_generation: null, rebuild_required: 1, data_revision: 0 },
    ]);
    db.exec("INSERT INTO player_id_aliases VALUES ('old', 'new')");
    expect(db.prepare("SELECT alias_id FROM player_id_aliases WHERE canonical_id = ?").all("new")).toEqual([{ alias_id: "old" }]);
  } finally {
    db.close();
  }
});

test("event migration keeps old rows untagged and the event tag query reads the maintained counts", () => {
  const eventTagsSql = file("src/games_search_index.rs").match(/pub const EVENT_TAGS_SQL: &str =\s*"([^"]+)";/)?.[1];
  expect(eventTagsSql).toBeTruthy();
  const db = new DatabaseSync(":memory:");
  try {
    db.exec(file("migrations/0001_games_search_index.sql"));
    db.exec("INSERT INTO games_search_index VALUES ('g1', 'alice', 'bob', 1, 2, 'resignation', 'kifu', 1, 'WIN_BLACK', 'RESIGN', '{}')");
    for (const name of [
      "0002_games_index_backfill_state.sql",
      "0003_games_search_index_player_ids.sql",
      "0004_player_rating_materialization.sql",
      "0005_games_search_index_event.sql",
      "0006_event_meta.sql",
      "0007_event_tag_counts.sql",
      "0008_search_name_counts.sql",
    ]) {
      db.exec(file(`migrations/${name}`));
    }
    // 既存の対局は event / origin_url を持たないまま残り、タグ一覧には出ない。
    expect(db.prepare("SELECT game_id, event, origin_url FROM games_search_index").all()).toEqual([
      { game_id: "g1", event: null, origin_url: null },
    ]);
    expect(db.prepare(eventTagsSql!).all()).toEqual([]);

    const insert = db.prepare(
      `INSERT INTO games_search_index
       (game_id, sente_name, gote_name, started_at_ms, ended_at_ms, result_kind, source,
        moves_count, wire_result_kind, end_reason, clock_json, event)
       VALUES (?, 'a', 'b', 1, 2, 'resignation', ?, 1, 'WIN_BLACK', 'RESIGN', 'null', ?)`,
    );
    const rows: Array<[string, string, string | null]> = [
      ["u1", "upload", "WCSC36"],
      ["u2", "upload", "WCSC36"],
      ["u3", "upload", "WCSC36"],
      ["u4", "upload", "Denryu"],
      ["u5", "upload", "Alpha"],
      ["u6", "upload", ""],
      ["u7", "upload", null],
      ["w1", "wdoor", "floodgate-300-10F"],
      ["w2", "wdoor", "floodgate-300-10F"],
      // 同じ event 名でも source が違えば別の行になる。
      ["w3", "wdoor", "Alpha"],
    ];
    for (const row of rows) insert.run(...row);

    // 件数の多い順、同数は event 昇順 (さらに source 昇順)。空文字と NULL は数えない。
    expect(db.prepare(eventTagsSql!).all()).toEqual([
      { event: "WCSC36", source: "upload", games: 3 },
      { event: "floodgate-300-10F", source: "wdoor", games: 2 },
      { event: "Alpha", source: "upload", games: 1 },
      { event: "Alpha", source: "wdoor", games: 1 },
      { event: "Denryu", source: "upload", games: 1 },
    ]);

    // 一覧は対局の表を読まない。event 完全一致検索は、終局の新しい順に並んだ部分 index で引ける。
    const plan = (sql: string) =>
      (db.prepare(`EXPLAIN QUERY PLAN ${sql}`).all() as Array<{ detail: string }>)
        .map((row) => row.detail)
        .join("\n");
    expect(plan(eventTagsSql!)).not.toContain("games_search_index");
    expect(plan("SELECT * FROM games_search_index WHERE event = ? ORDER BY ended_at_ms DESC")).toBe(
      "SEARCH games_search_index USING INDEX games_search_index_event_ended_at_ms (event=?)",
    );
  } finally {
    db.close();
  }
});

test("event tag counts start from the stored games and follow every change to them", () => {
  const eventTagsSql = file("src/games_search_index.rs").match(/pub const EVENT_TAGS_SQL: &str =\s*"([^"]+)";/)![1]!;
  const db = new DatabaseSync(":memory:");
  try {
    for (const name of [
      "0001_games_search_index.sql",
      "0002_games_index_backfill_state.sql",
      "0003_games_search_index_player_ids.sql",
      "0004_player_rating_materialization.sql",
      "0005_games_search_index_event.sql",
      "0006_event_meta.sql",
    ]) {
      db.exec(file(`migrations/${name}`));
    }
    const upsert = db.prepare(
      `INSERT INTO games_search_index
       (game_id, sente_name, gote_name, started_at_ms, ended_at_ms, result_kind, source,
        moves_count, wire_result_kind, end_reason, clock_json, event)
       VALUES (?, 'a', 'b', 1, 2, 'resignation', ?, 1, 'WIN_BLACK', 'RESIGN', 'null', ?)
       ON CONFLICT(game_id) DO UPDATE SET source=excluded.source, event=excluded.event`,
    );
    upsert.run("g1", "upload", "A");
    upsert.run("g2", "upload", "A");
    upsert.run("g3", "wdoor", "B");
    upsert.run("g4", "kifu", null);
    upsert.run("g5", "upload", "");
    db.exec(file("migrations/0007_event_tag_counts.sql"));

    const counts = () => db.prepare(eventTagsSql).all();
    const recounted = () =>
      db
        .prepare(
          "SELECT event, source, COUNT(*) AS games FROM games_search_index WHERE event IS NOT NULL AND event <> '' GROUP BY event, source ORDER BY games DESC, event ASC, source ASC",
        )
        .all();
    expect(counts()).toEqual([
      { event: "A", source: "upload", games: 2 },
      { event: "B", source: "wdoor", games: 1 },
    ]);

    const changes: Array<[string, () => void]> = [
      ["新しい対局", () => upsert.run("g6", "upload", "C")],
      ["同じ内容の書き直し", () => upsert.run("g1", "upload", "A")],
      ["event の変更", () => upsert.run("g2", "upload", "C")],
      ["source の変更", () => upsert.run("g1", "wdoor", "A")],
      ["event を付ける", () => upsert.run("g4", "kifu", "C")],
      ["空の event を埋める", () => upsert.run("g5", "upload", "B")],
      ["event を外す", () => upsert.run("g3", "wdoor", null)],
      ["event を空にする", () => upsert.run("g6", "upload", "")],
      ["関係しない列の更新", () => db.exec("UPDATE games_search_index SET black_player_id = 'p'")],
      ["1 局の削除", () => db.exec("DELETE FROM games_search_index WHERE game_id = 'g2'")],
    ];
    for (const [label, change] of changes) {
      change();
      expect(counts(), label).toEqual(recounted());
    }
    expect(counts()).toEqual([
      { event: "A", source: "wdoor", games: 1 },
      { event: "B", source: "upload", games: 1 },
      { event: "C", source: "kifu", games: 1 },
    ]);
    db.exec("DELETE FROM games_search_index");
    expect(counts()).toEqual([]);
  } finally {
    db.close();
  }
});

test("player name counts start from the stored games and follow every change to them", () => {
  const db = new DatabaseSync(":memory:");
  try {
    for (const name of [
      "0001_games_search_index.sql",
      "0002_games_index_backfill_state.sql",
      "0003_games_search_index_player_ids.sql",
      "0004_player_rating_materialization.sql",
      "0005_games_search_index_event.sql",
      "0006_event_meta.sql",
      "0007_event_tag_counts.sql",
    ]) {
      db.exec(file(`migrations/${name}`));
    }
    const upsert = db.prepare(
      `INSERT INTO games_search_index
       (game_id, sente_name, gote_name, started_at_ms, ended_at_ms, result_kind, source,
        moves_count, wire_result_kind, end_reason, clock_json)
       VALUES (?, ?, ?, 1, 2, 'resignation', 'kifu', 1, 'WIN_BLACK', 'RESIGN', 'null')
       ON CONFLICT(game_id) DO UPDATE SET sente_name=excluded.sente_name, gote_name=excluded.gote_name`,
    );
    upsert.run("g1", "alice", "bob");
    upsert.run("g2", "bob", "carol");
    upsert.run("g3", "dave", "dave");
    db.exec(file("migrations/0008_search_name_counts.sql"));

    const counts = () => db.prepare("SELECT name, games FROM player_name_counts ORDER BY name").all();
    const recounted = () =>
      db
        .prepare(
          "SELECT name, COUNT(*) AS games FROM (SELECT sente_name AS name FROM games_search_index UNION ALL SELECT gote_name FROM games_search_index) GROUP BY name ORDER BY name",
        )
        .all();
    expect(counts()).toEqual([
      { name: "alice", games: 1 },
      { name: "bob", games: 2 },
      { name: "carol", games: 1 },
      { name: "dave", games: 2 },
    ]);

    const changes: Array<[string, () => void]> = [
      ["新しい対局", () => upsert.run("g4", "alice", "erin")],
      ["同じ名前どうしの新しい対局", () => upsert.run("g5", "frank", "frank")],
      ["同じ内容の書き直し", () => upsert.run("g1", "alice", "bob")],
      ["先手の名前の変更", () => upsert.run("g1", "carol", "bob")],
      ["先後の入れ替え", () => upsert.run("g1", "bob", "carol")],
      ["同じ名前どうしへの変更", () => upsert.run("g2", "bob", "bob")],
      ["同じ名前どうしからの変更", () => upsert.run("g3", "dave", "alice")],
      ["関係しない列の更新", () => db.exec("UPDATE games_search_index SET black_player_id = 'p'")],
      ["同じ名前どうしの対局の削除", () => db.exec("DELETE FROM games_search_index WHERE game_id = 'g5'")],
      ["1 局の削除", () => db.exec("DELETE FROM games_search_index WHERE game_id = 'g1'")],
    ];
    for (const [label, change] of changes) {
      change();
      expect(counts(), label).toEqual(recounted());
    }
    db.exec("DELETE FROM games_search_index");
    expect(counts()).toEqual([]);
  } finally {
    db.close();
  }
});

test("remembered search totals are dropped only when a change can alter a search result", () => {
  const db = new DatabaseSync(":memory:");
  try {
    for (const name of [
      "0001_games_search_index.sql",
      "0002_games_index_backfill_state.sql",
      "0003_games_search_index_player_ids.sql",
      "0004_player_rating_materialization.sql",
      "0005_games_search_index_event.sql",
      "0006_event_meta.sql",
      "0007_event_tag_counts.sql",
      "0008_search_name_counts.sql",
      "0009_search_totals.sql",
    ]) {
      db.exec(file(`migrations/${name}`));
    }
    const insert = (id: string) =>
      db
        .prepare(
          `INSERT INTO games_search_index
           (game_id, sente_name, gote_name, started_at_ms, ended_at_ms, result_kind, source,
            moves_count, wire_result_kind, end_reason, clock_json)
           VALUES (?, 'alice', 'bob', 1, 2, 'resignation', 'kifu', 1, 'WIN_BLACK', 'RESIGN', 'null')`,
        )
        .run(id);
    insert("g1");
    const update = (assignment: string) => () => db.exec(`UPDATE games_search_index SET ${assignment} WHERE game_id = 'g1'`);
    const changes: Array<[string, () => void, boolean]> = [
      ["新しい対局", () => insert("g2"), false],
      ["対局の削除", () => db.exec("DELETE FROM games_search_index WHERE game_id = 'g2'"), false],
      ["先手の名前", update("sente_name = 'carol'"), false],
      ["後手の名前", update("gote_name = 'carol'"), false],
      ["終局時刻", update("ended_at_ms = 3"), false],
      ["終わり方", update("result_kind = 'draw'"), false],
      ["source", update("source = 'floodgate'"), false],
      ["event を付ける", update("event = 'E'"), false],
      ["event を外す", update("event = NULL"), false],
      ["同じ値の書き直し", update("sente_name = sente_name, event = event"), true],
      ["検索条件にない列", update("black_player_id = 'p', moves_count = 2"), true],
    ];
    for (const [label, change, kept] of changes) {
      db.exec("INSERT OR REPLACE INTO search_totals VALUES ('key', 1)");
      change();
      expect(db.prepare("SELECT COUNT(*) AS n FROM search_totals").get(), label).toEqual({ n: kept ? 1 : 0 });
    }
  } finally {
    db.close();
  }
});
