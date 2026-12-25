//! `GameRoom` を `tokio` 非同期ランタイムで駆動するループ層。
//!
//! - 2 つの [`crate::port::ClientTransport`] と 1 つの [`crate::port::Broadcaster`] を
//!   受け取り、対局終了まで行受信 → `handle_line` → 配信 → 状態遷移を回す。
//! - 行受信と時間切れアラームを `tokio::select!` で同時待ちする。
//! - 配信先のマッピング（[`crate::game::room::BroadcastTarget`] → 物理経路）を
//!   ここで一元化する（Spectators / All の経路を配信層側で明文化する意図）。
//! - I/O が必要なため、本モジュールは `tokio-transport` フィーチャ下でのみコンパイルされる。

use std::time::Duration;

use tokio::time::{Instant, sleep_until};

use crate::error::{ServerError, TransportError};
use crate::game::result::GameResult;
use crate::game::room::{BroadcastEntry, BroadcastTarget, GameRoom, GameStatus, HandleOutcome};
use crate::port::{BroadcastTag, Broadcaster, ClientTransport};
use crate::types::{Color, RoomId};

/// `recv_line` に渡す「実質無限」のタイムアウト（10 年）。手番外の対局者は
/// この値で待機し、外側の `sleep_until` で手番側の時計切れを別途駆動する。
const NEAR_INFINITE: Duration = Duration::from_secs(60 * 60 * 24 * 365 * 10);

/// 通信遅延を見越した時計超過の追加猶予。手番側の残時間が 0 になっても
/// この時間内なら `recv_line` を待ち続け、ネットワーク往復のばらつきを吸収する。
const TIMEUP_GRACE_MS: u64 = 250;

/// `GameRoom` を `tokio` で回すランループ。
///
/// `now_ms` は `GameRoom` の手番開始時刻と同じ単調時計域のミリ秒時刻を返す。
/// テストでは部屋の開始時刻と同期した仮想時計を渡す。
/// 対局終了まで処理し、最終結果を返す。
///
/// # 配信規約
///
/// - `BroadcastTarget::Black` / `White` → 該当 `ClientTransport::send_line`（個別宛）
/// - `BroadcastTarget::Players` → 両 `ClientTransport::send_line`
/// - `BroadcastTarget::Spectators` → `Broadcaster::broadcast_tag(Spectator)`
/// - `BroadcastTarget::All` → 両 `ClientTransport::send_line` + `broadcast_tag(Spectator)`
///
/// `Broadcaster::broadcast_room` は使わない（対局者へ二重配信されてしまうため）。
pub async fn run_room<TBlack, TWhite, B, F>(
    room: &mut GameRoom,
    sente_io: &mut TBlack,
    gote_io: &mut TWhite,
    broadcaster: &B,
    room_id: &RoomId,
    mut now_ms: F,
) -> Result<GameResult, ServerError>
where
    TBlack: ClientTransport,
    TWhite: ClientTransport,
    B: Broadcaster,
    F: FnMut() -> u64,
{
    loop {
        // 1. 終局チェック。`Finished` 状態なら結果を取り出して終了。
        if let GameStatus::Finished(result) = room.status() {
            return Ok(result.clone());
        }

        // 2. 手番側の時計切れ deadline を計算。`Playing` 中のみ有効で、それ以外は
        //    `NEAR_INFINITE` を待つ（AGREE 待ち中など）。
        let deadline = compute_deadline(room, now_ms());

        // 3. 行受信 or 時間切れアラームを race。
        let event = tokio::select! {
            r = sente_io.recv_line(NEAR_INFINITE) => Event::Recv(Color::Black, r),
            r = gote_io.recv_line(NEAR_INFINITE) => Event::Recv(Color::White, r),
            _ = sleep_until(deadline) => Event::TimeUp,
        };

        let handle_result = match event {
            Event::Recv(from, Ok(line)) => room.handle_line(from, &line, now_ms())?,
            Event::Recv(from, Err(TransportError::Closed)) => room.force_abnormal(from),
            Event::Recv(from, Err(TransportError::Timeout)) => {
                // recv_line に NEAR_INFINITE を渡しているため通常起きない。
                // 起きた場合はアダプタ独自のアイドルタイムアウトと推定し、当該対局者を
                // 切断扱いにして異常終了させる（勝敗側を取り違えないよう `from` を使う）。
                room.force_abnormal(from)
            }
            Event::Recv(_, Err(e)) => return Err(ServerError::Transport(e)),
            Event::TimeUp => {
                let loser_core = room.position().side_to_move();
                let loser: Color = loser_core.into();
                room.force_time_up(loser)
            }
        };

        // 4. broadcasts を物理経路に落とし込む。
        dispatch_broadcasts(
            &handle_result.broadcasts,
            sente_io,
            gote_io,
            broadcaster,
            room_id,
            matches!(handle_result.outcome, HandleOutcome::GameEnded(_)),
        )
        .await?;

        // 5. 終局を検出したら結果を返す。
        if let HandleOutcome::GameEnded(result) = handle_result.outcome {
            return Ok(result);
        }
    }
}

enum Event {
    /// 当該対局者から 1 行（または I/O エラー）が届いた。
    Recv(Color, Result<crate::types::CsaLine, TransportError>),
    /// 手番側の時計切れアラーム。
    TimeUp,
}

// 受信のたびに猶予を付け直さず、手番開始時刻と再接続補償から固定した期限を使う。
fn compute_deadline(room: &GameRoom, now_ms: u64) -> Instant {
    let Some(deadline_ms) = room.current_turn_deadline_with_margin_ms() else {
        return Instant::now() + NEAR_INFINITE;
    };
    let wait_ms = deadline_ms.saturating_add(TIMEUP_GRACE_MS).saturating_sub(now_ms);
    Instant::now() + Duration::from_millis(wait_ms)
}

async fn dispatch_broadcasts<TBlack, TWhite, B>(
    entries: &[BroadcastEntry],
    sente_io: &mut TBlack,
    gote_io: &mut TWhite,
    broadcaster: &B,
    room_id: &RoomId,
    game_ended: bool,
) -> Result<(), ServerError>
where
    TBlack: ClientTransport,
    TWhite: ClientTransport,
    B: Broadcaster,
{
    for entry in entries {
        // 終局確定後は切断側への送信失敗で、相手への通知と結果の返却を止めない。
        if matches!(
            entry.target,
            BroadcastTarget::Black | BroadcastTarget::Players | BroadcastTarget::All
        ) && let Err(error) = sente_io.send_line(&entry.line).await
            && !game_ended
        {
            return Err(ServerError::Transport(error));
        }
        if matches!(
            entry.target,
            BroadcastTarget::White | BroadcastTarget::Players | BroadcastTarget::All
        ) && let Err(error) = gote_io.send_line(&entry.line).await
            && !game_ended
        {
            return Err(ServerError::Transport(error));
        }
        if matches!(entry.target, BroadcastTarget::Spectators | BroadcastTarget::All) {
            broadcaster.broadcast_tag(room_id, BroadcastTag::Spectator, &entry.line).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::clock::{ClockSpec, SecondsCountdownClock};
    use crate::game::room::GameRoomConfig;
    use crate::types::{CsaLine, GameId, IpKey, PlayerName};
    use rshogi_core::types::EnteringKingRule;
    use std::cell::RefCell;
    use std::rc::Rc;
    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

    /// テスト用の単方向 transport。
    /// - `tx` で外部から行（または I/O エラー）を 1 件ずつ送り込み、`recv_line` で 1 件ずつ受け取る。
    ///   `tokio::sync::mpsc` を使うことで `select!` の競合を制御し、
    ///   テスト側が `sleep` を挟むことで対局者の発話順を確定できる。
    /// - `outbox` には `send_line` で書き込まれた行が記録される。
    /// - 送信ハンドル `tx` がドロップされて受信が `None` を返したら `TransportError::Closed`。
    type Outbox = Rc<RefCell<Vec<CsaLine>>>;

    struct MockTransport {
        rx: UnboundedReceiver<Result<CsaLine, TransportError>>,
        outbox: Outbox,
        peer: IpKey,
        closed: bool,
    }

    struct MockHandles {
        transport: MockTransport,
        tx: UnboundedSender<Result<CsaLine, TransportError>>,
        outbox: Outbox,
    }

    impl MockHandles {
        fn build(label: &str) -> MockHandles {
            let (tx, rx) = unbounded_channel();
            let outbox = Rc::new(RefCell::new(Vec::new()));
            let transport = MockTransport {
                rx,
                outbox: outbox.clone(),
                peer: IpKey::new(label),
                closed: false,
            };
            MockHandles {
                transport,
                tx,
                outbox,
            }
        }
    }

    impl ClientTransport for MockTransport {
        async fn recv_line(&mut self, _timeout: Duration) -> Result<CsaLine, TransportError> {
            let result = match self.rx.recv().await {
                Some(item) => item,
                None => Err(TransportError::Closed),
            };
            if matches!(result, Err(TransportError::Closed)) {
                self.closed = true;
            }
            result
        }

        async fn send_line(&mut self, line: &CsaLine) -> Result<(), TransportError> {
            if self.closed {
                return Err(TransportError::Closed);
            }
            self.outbox.borrow_mut().push(line.clone());
            Ok(())
        }

        async fn close(&mut self) -> Result<(), TransportError> {
            Ok(())
        }

        fn peer_id(&self) -> IpKey {
            self.peer.clone()
        }
    }

    struct MockBroadcaster {
        sent: Rc<RefCell<Vec<(BroadcastTag, CsaLine)>>>,
    }

    impl Broadcaster for MockBroadcaster {
        async fn broadcast_room(
            &self,
            _room_id: &RoomId,
            _line: &CsaLine,
        ) -> Result<(), TransportError> {
            Ok(())
        }

        async fn broadcast_tag(
            &self,
            _room_id: &RoomId,
            tag: BroadcastTag,
            line: &CsaLine,
        ) -> Result<(), TransportError> {
            self.sent.borrow_mut().push((tag, line.clone()));
            Ok(())
        }
    }

    fn make_room() -> GameRoom {
        let config = GameRoomConfig {
            game_id: GameId::new("g1"),
            black: PlayerName::new("alice"),
            white: PlayerName::new("bob"),
            max_moves: 256,
            time_margin_ms: 0,
            entering_king_rule: EnteringKingRule::Point24,
            initial_sfen: None,
        };
        let clock = Box::new(SecondsCountdownClock::new(60, 5));
        GameRoom::new(config, clock).expect("valid test config")
    }

    fn line(s: &str) -> CsaLine {
        CsaLine::new(s)
    }

    /// 1 ステップ分の擬似時間を進めるための短い sleep（仮想時計上で 10ms）。
    /// `select!` の決定論的な進行を確保するため、各 push の間に挟む。
    async fn advance() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn run_returns_abnormal_when_disconnected_transport_rejects_writes() {
        let mut room = make_room();
        let MockHandles {
            transport: mut sente,
            tx: sente_tx,
            outbox: _sente_out,
        } = MockHandles::build("sente");
        let MockHandles {
            transport: mut gote,
            tx: gote_tx,
            outbox: gote_out,
        } = MockHandles::build("gote");
        let bcast = MockBroadcaster {
            sent: Rc::new(RefCell::new(Vec::new())),
        };

        let driver = async {
            // 双方 AGREE で Playing 入り → sente が切断（Closed）を送る。
            sente_tx.send(Ok(line("AGREE"))).unwrap();
            advance().await;
            gote_tx.send(Ok(line("AGREE"))).unwrap();
            advance().await;
            sente_tx.send(Err(TransportError::Closed)).unwrap();
        };

        let room_id = RoomId::new("g1");
        let start = Instant::now();
        let runner = run_room(&mut room, &mut sente, &mut gote, &bcast, &room_id, || {
            start.elapsed().as_millis() as u64
        });
        let (_, result) = tokio::join!(driver, runner);
        let result = result.unwrap();

        // Playing 中の sente 切断 → winner=White の Abnormal。
        assert!(matches!(
            result,
            GameResult::Abnormal {
                winner: Some(Color::White),
            }
        ));
        assert!(gote_out.borrow().iter().any(|line| line.as_str() == "#WIN"));
        assert!(bcast.sent.borrow().iter().any(|(_, line)| line.as_str() == "#ABNORMAL"));
    }

    fn ready_room(clock: ClockSpec, margin_ms: u64, started_ms: u64) -> GameRoom {
        let config = GameRoomConfig {
            game_id: GameId::new("g1"),
            black: PlayerName::new("alice"),
            white: PlayerName::new("bob"),
            max_moves: 256,
            time_margin_ms: margin_ms,
            entering_king_rule: EnteringKingRule::Point24,
            initial_sfen: None,
        };
        let mut room = GameRoom::new(config, clock.build_clock()).unwrap();
        room.handle_line(Color::Black, &line("AGREE"), started_ms).unwrap();
        room.handle_line(Color::White, &line("AGREE"), started_ms).unwrap();
        room
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn keepalives_preserve_deadline_including_margin_and_reconnect_credit() {
        let mut room = ready_room(
            ClockSpec::Countdown {
                total_time_sec: 1,
                byoyomi_sec: 0,
                black_total_time_sec: None,
                white_total_time_sec: None,
            },
            500,
            10_000,
        );
        room.restore_current_turn_reconnect_credit_ms(700, 700);
        let mut sente = MockHandles::build("sente");
        let mut gote = MockHandles::build("gote");
        let bcast = MockBroadcaster {
            sent: Rc::new(RefCell::new(Vec::new())),
        };
        let room_id = RoomId::new("g1");
        let start = Instant::now();
        let driver = async {
            for at_ms in [500, 1_000, 2_000, 3_000, 3_400] {
                sleep_until(start + Duration::from_millis(at_ms)).await;
                sente.tx.send(Ok(line(""))).unwrap();
                gote.tx.send(Ok(line(""))).unwrap();
            }
        };
        let runner = async {
            let result = run_room(
                &mut room,
                &mut sente.transport,
                &mut gote.transport,
                &bcast,
                &room_id,
                || 10_000 + start.elapsed().as_millis() as u64,
            )
            .await;
            (result, start.elapsed())
        };
        let (_, (result, elapsed)) = tokio::join!(driver, runner);
        assert!(matches!(
            result.unwrap(),
            GameResult::TimeUp {
                loser: Color::Black
            }
        ));
        // 秒切り捨て猶予999ms、通信マージン500ms、再接続補償700ms、通信猶予250ms。
        assert!(
            (Duration::from_millis(3_449)..=Duration::from_millis(3_450)).contains(&elapsed),
            "{elapsed:?}"
        );
        assert!(sente.outbox.borrow().iter().any(|line| line.as_str() == "#TIME_UP"));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn turn_changes_reset_byoyomi_and_preserve_fischer_increment() {
        for (clock, expected_ms) in [
            (
                ClockSpec::Countdown {
                    total_time_sec: 2,
                    byoyomi_sec: 3,
                    black_total_time_sec: None,
                    white_total_time_sec: None,
                },
                8_249,
            ),
            (
                ClockSpec::Fischer {
                    total_time_sec: 3,
                    increment_sec: 3,
                    black_total_time_sec: None,
                    white_total_time_sec: None,
                },
                12_249,
            ),
        ] {
            let mut room = ready_room(clock, 0, 0);
            let mut sente = MockHandles::build("sente");
            let mut gote = MockHandles::build("gote");
            let bcast = MockBroadcaster {
                sent: Rc::new(RefCell::new(Vec::new())),
            };
            let room_id = RoomId::new("g1");
            let start = Instant::now();
            let driver = async {
                sleep_until(start + Duration::from_millis(1_500)).await;
                sente.tx.send(Ok(line("+7776FU"))).unwrap();
                sleep_until(start + Duration::from_millis(3_000)).await;
                gote.tx.send(Ok(line("-3334FU"))).unwrap();
                sleep_until(start + Duration::from_millis(4_000)).await;
                sente.tx.send(Ok(line(""))).unwrap();
            };
            let runner = async {
                let result = run_room(
                    &mut room,
                    &mut sente.transport,
                    &mut gote.transport,
                    &bcast,
                    &room_id,
                    || start.elapsed().as_millis() as u64,
                )
                .await;
                (result, start.elapsed())
            };
            let (_, (result, elapsed)) = tokio::join!(driver, runner);
            assert!(matches!(
                result.unwrap(),
                GameResult::TimeUp {
                    loser: Color::Black
                }
            ));
            assert!(
                (Duration::from_millis(expected_ms)..=Duration::from_millis(expected_ms + 2))
                    .contains(&elapsed),
                "{elapsed:?}"
            );
            let outbox = sente.outbox.borrow();
            assert!(outbox.iter().any(|line| line.as_str() == "+7776FU,T1"));
            assert!(outbox.iter().any(|line| line.as_str() == "-3334FU,T1"));
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn expired_deadline_does_not_grant_margin_or_grace_again() {
        let mut room = ready_room(
            ClockSpec::Countdown {
                total_time_sec: 1,
                byoyomi_sec: 0,
                black_total_time_sec: None,
                white_total_time_sec: None,
            },
            500,
            10_000,
        );
        let mut sente = MockHandles::build("sente");
        let mut gote = MockHandles::build("gote");
        let bcast = MockBroadcaster {
            sent: Rc::new(RefCell::new(Vec::new())),
        };
        let room_id = RoomId::new("g1");
        let start = Instant::now();
        let result = run_room(
            &mut room,
            &mut sente.transport,
            &mut gote.transport,
            &bcast,
            &room_id,
            || 13_000 + start.elapsed().as_millis() as u64,
        )
        .await
        .unwrap();
        assert!(matches!(
            result,
            GameResult::TimeUp {
                loser: Color::Black
            }
        ));
        assert!(start.elapsed() <= Duration::from_millis(1));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn invalid_input_returns_error_without_restarting_turn_clock() {
        let mut room = ready_room(
            ClockSpec::Countdown {
                total_time_sec: 1,
                byoyomi_sec: 0,
                black_total_time_sec: None,
                white_total_time_sec: None,
            },
            0,
            0,
        );
        let deadline = room.current_turn_deadline_ms();
        let mut sente = MockHandles::build("sente");
        let mut gote = MockHandles::build("gote");
        let bcast = MockBroadcaster {
            sent: Rc::new(RefCell::new(Vec::new())),
        };
        let room_id = RoomId::new("g1");
        let start = Instant::now();
        for at_ms in [500, 1_000, 1_500] {
            let driver = async {
                sleep_until(start + Duration::from_millis(at_ms)).await;
                sente.tx.send(Ok(line("AGREE"))).unwrap();
            };
            let runner = run_room(
                &mut room,
                &mut sente.transport,
                &mut gote.transport,
                &bcast,
                &room_id,
                || start.elapsed().as_millis() as u64,
            );
            let (_, result) = tokio::join!(driver, runner);
            assert!(matches!(result, Err(ServerError::State(_))));
            assert_eq!(room.current_turn_deadline_ms(), deadline);
            assert!(start.elapsed() <= Duration::from_millis(at_ms + 1));
        }
        let result = run_room(
            &mut room,
            &mut sente.transport,
            &mut gote.transport,
            &bcast,
            &room_id,
            || start.elapsed().as_millis() as u64,
        )
        .await
        .unwrap();
        assert!(matches!(
            result,
            GameResult::TimeUp {
                loser: Color::Black
            }
        ));
        assert!(
            (Duration::from_millis(2_249)..=Duration::from_millis(2_250))
                .contains(&start.elapsed())
        );
    }
}
