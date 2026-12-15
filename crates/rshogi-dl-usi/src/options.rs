//! USI オプションの定義。`usi` の応答と `setoption` の解釈はどちらも [`OPTIONS`] から引く。

use anyhow::{Result, ensure};
use rshogi_core::types::EnteringKingRule;

use super::{Engine, root_mate};
use rshogi_dl::cache::PolicyStorage;
use rshogi_dl::onnx::{GpuProvider, MAX_INTRA_THREADS, parse_tensorrt_batch_profiles};
use rshogi_mcts::{BestMoveMode, DrawValueMode, FpuMode, HandRepetitionMode, LcbSpread};

type SpinParser = fn(&str, i64, i64, &str) -> Result<i64>;

/// `Text` と `Combo` の `set` は、値を拒否するなら設定を変える前にエラーを返す。
enum Setting {
    Spin {
        default: i64,
        min: i64,
        max: i64,
        parse: SpinParser,
        set: fn(&mut Engine, i64),
    },
    Check {
        default: bool,
        set: fn(&mut Engine, bool),
    },
    Text {
        default: &'static str,
        set: fn(&mut Engine, &str) -> Result<()>,
    },
    Combo {
        default: &'static str,
        vars: &'static [&'static str],
        set: fn(&mut Engine, &str) -> Result<()>,
    },
}

pub(super) struct OptionSpec {
    name: &'static str,
    setting: Setting,
}

const fn spin(
    name: &'static str,
    default: i64,
    min: i64,
    max: i64,
    set: fn(&mut Engine, i64),
) -> OptionSpec {
    OptionSpec {
        name,
        setting: Setting::Spin {
            default,
            min,
            max,
            parse: parse_spin::<i64>,
            set,
        },
    }
}

fn parse_spin<T>(text: &str, min: i64, max: i64, label: &str) -> Result<i64>
where
    T: std::str::FromStr<Err = std::num::ParseIntError> + TryInto<i64>,
{
    let parsed = text.parse::<T>()?;
    let value = parsed.try_into().map_err(|_| anyhow::anyhow!("invalid {label}"))?;
    ensure!((min..=max).contains(&value), "invalid {label}");
    Ok(value)
}

const fn check(name: &'static str, default: bool, set: fn(&mut Engine, bool)) -> OptionSpec {
    OptionSpec {
        name,
        setting: Setting::Check { default, set },
    }
}

const fn text(
    name: &'static str,
    default: &'static str,
    set: fn(&mut Engine, &str) -> Result<()>,
) -> OptionSpec {
    OptionSpec {
        name,
        setting: Setting::Text { default, set },
    }
}

fn set_draw_ply(engine: &mut Engine, value: i64) {
    engine.config.max_game_ply = if value == 0 { 100_000 } else { value as i32 };
}

/// 並び順が `usi` 応答の出力順になる。
pub(super) const OPTIONS: &[OptionSpec] = &[
    text("DNN_Model", "model.onnx", |engine, value| {
        ensure!(!value.is_empty(), "empty DNN_Model");
        engine.model = value.into();
        Ok(())
    }),
    spin("Device", 0, -1, 15, |engine, value| engine.device = value as i32)
        .with_spin_parser(parse_spin::<i32>),
    check("CudaTF32", true, |engine, value| engine.cuda_tf32 = value),
    check("TensorRT", false, |engine, value| engine.use_tensorrt = value),
    check("TensorRTGraph", false, |engine, value| engine.tensorrt_graph = value),
    text("TensorRTCacheDir", "<empty>", |engine, value| {
        engine.tensorrt_cache = match value {
            "" | "<empty>" => None,
            path => Some(path.into()),
        };
        Ok(())
    }),
    spin("NNCacheMiB", 0, 0, 1024, |engine, value| engine.cache_mib = value as usize)
        .with_spin_parser(parse_spin::<usize>),
    spin("DNN_Batch_Size", 1, 1, 256, |engine, value| {
        engine.config.batch_size = value as usize
    })
    .with_spin_parser(parse_spin::<usize>),
    spin("TreeMemoryMB", 0, 0, 65536, |engine, value| {
        engine.config.tree_memory_mb = value as usize;
    })
    .with_spin_parser(parse_spin::<usize>),
    spin("C_init", 150, 1, 10_000, |engine, value| {
        engine.config.cpuct = value as f32 / 100.0;
    })
    .with_spin_parser(parse_spin::<u32>),
    spin("Softmax_Temperature", 100, 1, 10_000, |engine, value| {
        engine.config.temperature = value as f32 / 100.0;
    })
    .with_spin_parser(parse_spin::<u32>),
    spin("MaxMovesToDraw", 512, 0, 100_000, set_draw_ply),
    spin("MoveOverhead", 50, 0, 10_000, |engine, value| engine.overhead = value as u64)
        .with_spin_parser(parse_spin::<u64>),
    OptionSpec {
        name: "EnteringKingRule",
        setting: Setting::Combo {
            default: "CSARule27",
            vars: &[
                "NoEnteringKing",
                "CSARule24",
                "CSARule24H",
                "CSARule27",
                "CSARule27H",
                "TryRule",
            ],
            set: |engine, value| {
                engine.config.entering_king_rule = EnteringKingRule::from_usi(value)
                    .ok_or_else(|| anyhow::anyhow!("invalid EnteringKingRule"))?;
                Ok(())
            },
        },
    },
    OptionSpec {
        name: "FpuMode",
        setting: Setting::Combo {
            default: "Fixed",
            vars: &["Fixed", "Cumulative", "Visited"],
            set: |engine, value| {
                engine.config.fpu_mode = match value {
                    "Fixed" => FpuMode::Fixed,
                    "Cumulative" => FpuMode::Cumulative,
                    "Visited" => FpuMode::Visited,
                    _ => anyhow::bail!("invalid FpuMode"),
                };
                Ok(())
            },
        },
    },
    spin("FpuReductionMilli", 270, 0, 1000, |engine, value| {
        engine.config.fpu_reduction = value as f32 / 1000.0
    }),
    spin("RootFpuReductionMilli", 0, 0, 1000, |engine, value| {
        engine.config.root_fpu_reduction = value as f32 / 1000.0
    }),
    spin("CpuctLogFactorMilli", 0, 0, 100000, |engine, value| {
        engine.config.cpuct_log.factor = value as f32 / 1000.0
    }),
    spin("C_base", 28288, 1, 1000000, |engine, value| {
        engine.config.cpuct_log.base = value as u32
    }),
    check("CpuctLogAddOne", false, |engine, value| engine.config.cpuct_log.add_one = value),
    check("RootHasOwnCpuct", false, |engine, value| {
        engine.config.root_has_own_cpuct = value
    }),
    spin("C_init_root", 150, 1, 10_000, |engine, value| {
        engine.config.root_cpuct = value as f32 / 100.0
    }),
    spin("RootCpuctLogFactorMilli", 0, 0, 100000, |engine, value| {
        engine.config.root_cpuct_log.factor = value as f32 / 1000.0
    }),
    spin("C_base_root", 28288, 1, 1000000, |engine, value| {
        engine.config.root_cpuct_log.base = value as u32
    }),
    check("RootCpuctLogAddOne", false, |engine, value| {
        engine.config.root_cpuct_log.add_one = value
    }),
    spin("CpuctStdevScaleMilli", 0, 0, 1000, |engine, value| {
        engine.config.stdev_scale = value as f32 / 1000.0
    }),
    spin("CpuctStdevPriorMilli", 200, 1, 1000, |engine, value| {
        engine.config.stdev_prior = value as f32 / 1000.0
    }),
    spin("CpuctStdevPriorWeightMilli", 2000, 1, 100000, |engine, value| {
        engine.config.stdev_prior_weight = value as f32 / 1000.0
    }),
    check("StagedExpansion", false, |e, v| e.config.staged_expansion = v),
    spin("RootExpansionTemperature", 100, 1, 10_000, |e, v| {
        e.config.root_expansion_temperature = v as f32 / 100.0;
    }),
    spin("UCT_Threads", 1, 1, 8, |e, v| e.config.threads = v as usize),
    spin("Draw_Ply", 512, 0, 100_000, set_draw_ply),
    spin("Eval_Coef", 600, 1, 10000, |engine, value| {
        engine.display.coefficient = value as f32
    }),
    check("ScoreFromBestMove", false, |engine, value| {
        engine.display.from_best_move = value
    }),
    spin("PV_Interval", 0, 0, i32::MAX as i64, |engine, value| {
        engine.pv_interval = std::time::Duration::from_millis(value as u64);
    }),
    spin("MultiPV", 1, 1, rshogi_core::movegen::MAX_MOVES as i64, |engine, value| {
        engine.display.multi_pv = value as usize
    }),
    check("DebugMessage", false, |engine, value| engine.display.debug_moves = value),
    spin("Resign_Threshold", 0, 0, 1000, |engine, value| {
        engine.display.resign_threshold = value as u16
    }),
    spin(
        "UCT_NodeLimit",
        super::DEFAULT_ROOT_VISIT_LIMIT as i64,
        0,
        1_000_000_000,
        |engine, value| {
            engine.visit_limit = value as u64;
        },
    ),
    check("LoadModelOptions", false, |engine, value| engine.load_model_options = value),
    OptionSpec {
        name: "DrawValueMode",
        setting: Setting::Combo {
            default: "Fixed",
            vars: &["Fixed", "Mover", "Root"],
            set: |engine, value| {
                engine.config.draw_value_mode = match value {
                    "Fixed" => DrawValueMode::Fixed,
                    "Mover" => DrawValueMode::Mover,
                    "Root" => DrawValueMode::Root,
                    _ => anyhow::bail!("invalid DrawValueMode"),
                };
                Ok(())
            },
        },
    },
    spin("Draw_Value_Black", 500, 0, 1000, |engine, value| {
        engine.config.mover_draw_values[0] = value as f32 / 1000.0
    }),
    spin("Draw_Value_White", 500, 0, 1000, |engine, value| {
        engine.config.mover_draw_values[1] = value as f32 / 1000.0
    }),
    spin("DrawValueBlack", 500, 0, 1000, |engine, value| {
        engine.config.root_draw_values[0] = value as f32 / 1000.0
    }),
    spin("DrawValueWhite", 500, 0, 1000, |engine, value| {
        engine.config.root_draw_values[1] = value as f32 / 1000.0
    }),
    OptionSpec {
        name: "HandRepetitionMode",
        setting: Setting::Combo {
            default: "Disabled",
            vars: &["Disabled", "LeafValue", "Proven"],
            set: |engine, value| {
                engine.config.hand_repetition = match value {
                    "Disabled" => HandRepetitionMode::Disabled,
                    "LeafValue" => HandRepetitionMode::LeafValue,
                    "Proven" => HandRepetitionMode::Proven,
                    _ => anyhow::bail!("invalid HandRepetitionMode"),
                };
                Ok(())
            },
        },
    },
    check("TwofoldRepetition", false, |engine, value| {
        engine.config.twofold_repetition = value
    }),
    check("GenerateAllLegalMoves", true, |engine, value| {
        engine.config.generate_all_legal_moves = value
    }),
    spin("Random_Ply", 0, 0, 1000, |e, v| e.config.random_ply = v as u32),
    spin("Random_Temperature", 10000, 0, 100000, |e, v| {
        e.config.random_temperature = v as u32
    }),
    spin("Random_Temperature_Drop", 1000, 0, 100000, |e, v| {
        e.config.random_temperature_drop = v as u32
    }),
    spin("Random_Cutoff", 15, 0, 1000, |e, v| e.config.random_cutoff = v as u32),
    spin("Random_Cutoff_Drop", 0, 0, 1000, |e, v| e.config.random_cutoff_drop = v as u32),
    check("PropagateOutcomeBounds", false, |e, v| e.config.outcome_bounds = v),
    check("CorrectProvenValues", false, |e, v| e.config.correct_proven_values = v),
    check("PreferMateDistance", false, |e, v| e.config.prefer_mate_distance = v),
    OptionSpec {
        name: "BestMoveMode",
        setting: Setting::Combo {
            default: "LowerConfidenceBound",
            vars: &["Visits", "VisitGatedQ", "LowerConfidenceBound"],
            set: |e, v| {
                e.config.best_move_mode = match v {
                    "Visits" => BestMoveMode::Visits,
                    "VisitGatedQ" => BestMoveMode::VisitGatedQ,
                    "LowerConfidenceBound" => BestMoveMode::LowerConfidenceBound,
                    _ => anyhow::bail!("invalid BestMoveMode"),
                };
                Ok(())
            },
        },
    },
    spin("BestQExponent", 40, 1, 1000, |e, v| e.config.best_q_exponent = v as u32),
    spin("BestQFloorMilli", 180, 0, 1000, |e, v| e.config.best_q_floor_milli = v as u32),
    spin("BestQStrictExponent", 25, 1, 1000, |e, v| {
        e.config.best_q_strict_exponent = v as u32
    }),
    spin("BestQStrictFloorMilli", 325, 0, 1000, |e, v| {
        e.config.best_q_strict_floor_milli = v as u32
    }),
    spin("BestQStrictBelowVisits", 100, 0, 1000000, |e, v| {
        e.config.best_q_strict_below_visits = v as u32
    }),
    OptionSpec {
        name: "BestLcbSpread",
        setting: Setting::Combo {
            default: "Fixed",
            vars: &["Fixed", "Measured"],
            set: |e, v| {
                e.config.best_lcb_spread = match v {
                    "Fixed" => LcbSpread::Fixed,
                    "Measured" => LcbSpread::Measured,
                    _ => anyhow::bail!("invalid BestLcbSpread"),
                };
                Ok(())
            },
        },
    },
    spin("BestLcbStdevsMilli", 1960, 0, 20000, |e, v| {
        e.config.best_lcb_stdevs_milli = v as u32
    }),
    spin("BestLcbMinVisitsMilli", 150, 0, 1000, |e, v| {
        e.config.best_lcb_min_visits_milli = v as u32
    }),
    check("BestLcbInPV", false, |e, v| e.config.best_lcb_in_variation = v),
    check("VirtualLoss", false, |engine, value| engine.config.virtual_loss = value),
    OptionSpec {
        name: "GpuProvider",
        setting: Setting::Combo {
            default: "CUDA",
            vars: &["CUDA", "DirectML"],
            set: |engine, value| {
                engine.gpu_provider = match value {
                    "CUDA" => GpuProvider::Cuda,
                    "DirectML" => GpuProvider::DirectMl,
                    _ => anyhow::bail!("invalid GpuProvider"),
                };
                Ok(())
            },
        },
    },
    check("TensorRTCachePerConfiguration", false, |engine, value| {
        engine.tensorrt.cache_per_configuration = value
    }),
    check("TensorRTTimingCache", false, |engine, value| {
        engine.tensorrt.timing_cache = value
    }),
    check("TensorRTContextMemorySharing", false, |engine, value| {
        engine.tensorrt.context_memory_sharing = value
    }),
    check("TensorRTLayerNormFP32", false, |engine, value| {
        engine.tensorrt.layer_norm_fp32 = value
    }),
    spin("InferenceThreads", 1, 1, MAX_INTRA_THREADS as i64, |engine, value| {
        engine.inference_threads = value as usize
    })
    .with_spin_parser(parse_spin::<usize>),
    OptionSpec {
        name: "NNCacheStorage",
        setting: Setting::Combo {
            default: "FullPolicy",
            vars: &["FullPolicy", "LegalMoves"],
            set: |engine, value| {
                engine.cache_storage = match value {
                    "FullPolicy" => PolicyStorage::FullPolicy,
                    "LegalMoves" => PolicyStorage::LegalMoves,
                    _ => anyhow::bail!("invalid NNCacheStorage"),
                };
                Ok(())
            },
        },
    },
    spin("NNMinBatchSize", 1, 1, 256, |engine, value| engine.min_batch = value as usize)
        .with_spin_parser(parse_spin::<usize>),
    check("TensorRTPadToGraph", false, |engine, value| engine.pad_to_graph = value),
    check("MoveHorizonTime", false, |e, value| e.clock.use_move_horizon = value),
    spin("NetworkDelay", 400, 0, 10000, |e, value| e.clock.timing.network_delay = value),
    spin("NetworkDelay2", 1400, 0, 10000, |e, value| {
        e.clock.timing.network_delay2 = value
    }),
    spin("MinimumThinkingTime", 2000, 0, 100000, |e, value| {
        e.clock.timing.minimum_thinking_time = value
    }),
    spin("SlowMover", 100, 1, 1000, |e, value| e.clock.timing.slow_mover = value as i32),
    check("RoundUpToFullSecond", true, |e, value| {
        e.clock.timing.round_up_to_full_second = value
    }),
    check("VisitLeadEarlyStop", false, |e, value| e.clock.early_stop = value),
    check("ExtendCloseSearch", false, |e, value| e.clock.extend = value),
    spin("VisitDistributionInterval", 100, 1, 1000000, |e, v| {
        e.clock.distribution.interval = v as u64
    }),
    spin("MinVisitKLGainMicros", 0, 0, 1000000, |e, v| {
        e.clock.distribution.min_gain = v as f64 / 1000000.0
    }),
    check("PolicyKLTime", false, |e, v| e.clock.distribution.scale_time = v),
    check("CompareConvergingLines", false, |e, v| e.clock.compare_converging_lines = v),
    check("UseTimeHistory", false, |e, value| {
        if e.track_time != value {
            e.time_usage = Default::default();
        }
        e.track_time = value;
    }),
    check("CountBatchDuplicateMisses", false, |e, value| e.count_duplicate_misses = value),
    check("ImmediateCacheHits", false, |e, value| e.config.immediate_cache_hits = value),
    check("ImmediateKnownLeaves", false, |e, value| {
        e.config.immediate_known_leaves = value
    }),
    spin("BatchTreePercent", 0, 0, 100, |e, value| {
        e.config.batch_tree_percent = value as u8
    }),
    spin("PrefetchRows", 0, 0, 255, |e, value| e.config.prefetch_rows = value as usize)
        .with_spin_parser(parse_spin::<usize>),
    check("ReuseSubtree", false, |e, value| e.reuse_subtree = value),
    spin("ReuseSubtreeMaxNodes", 0, 0, i32::MAX as i64, |e, v| {
        e.config.reuse_subtree_max_nodes = v as usize
    }),
    check("USI_Ponder", false, |e, v| e.display.ponder = v),
    check("Stochastic_Ponder", false, |e, v| e.stochastic_ponder = v),
    spin("LeafDfpnNodesLimit", 0, 0, 10000, |e, v| {
        e.config.leaf_dfpn_nodes_limit = v as u32
    }),
    check("RootMateSearch", true, |e, v| e.root_mate_enabled = v),
    spin("RootDfpnNodesLimit", 0, 0, i32::MAX as i64, |e, v| e.root_mate_nodes = v as u64),
    spin("RootDfpnTimeMillis", 300, 0, i32::MAX as i64, |e, v| e.root_mate_ms = v as u64),
    spin("DfPn_Hash", root_mate::DEFAULT_HASH_MIB as i64, 1, 4096, |e, v| {
        e.root_mate_hash = v as usize
    }),
    spin("DfPn_Min_Search_Millisecs", 300, 0, i32::MAX as i64, |e, v| {
        e.root_mate_ms = v as u64
    }),
    spin("PV_Mate_Search_Threads", 0, 0, 8, |e, v| e.config.pv_mate_threads = v as usize),
    spin("PV_Mate_Search_Nodes", 500_000, 1, 10_000_000, |e, v| {
        e.config.pv_mate_nodes = v as u64
    }),
    spin("RootChildMateSearchThreads", 0, 0, 8, |e, v| {
        e.config.root_child_mate_threads = v as usize
    }),
    spin("RootChildMateSearchNodes", 20_000, 1, 10_000_000, |e, v| {
        e.config.root_child_mate_nodes = v as u64
    }),
    spin("InferenceSlots", 1, 1, 8, |e, v| e.inference_slots = v as usize)
        .with_spin_parser(parse_spin::<usize>),
    OptionSpec {
        name: "LeafMatePlies",
        setting: Setting::Combo {
            default: "0",
            vars: &["0", "1", "3", "5"],
            set: |engine, value| {
                engine.config.leaf_mate_plies = match value {
                    "0" => 0,
                    "1" => 1,
                    "3" => 3,
                    "5" => 5,
                    _ => anyhow::bail!("invalid LeafMatePlies"),
                };
                Ok(())
            },
        },
    },
    check("OutgoingVisitStats", false, |e, v| e.config.outgoing_visit_stats = v),
    check("DiscardPendingLeafCollisions", false, |e, v| {
        e.config.discard_pending_leaf_collisions = v
    }),
    check("HistoryWindowRepetition", false, |e, v| e.config.history_window_repetition = v),
    check("MovePathSubtreeReuse", false, |e, v| e.config.move_path_subtree_reuse = v),
    check("GraphSearch", false, |e, v| e.config.graph_search = v),
    check("TranspositionStats", false, |e, v| e.config.transposition_stats = v),
    spin("WorkerBatches", 2, 1, 2, |e, v| e.config.worker_batches = v as usize),
    text("TensorRTBatchProfiles", "<empty>", |engine, value| {
        engine.tensorrt_batch_profiles = parse_tensorrt_batch_profiles(value)?;
        Ok(())
    }),
    check("LcbLeadEarlyStop", false, |e, v| e.clock.lcb_early_stop = v),
    spin("FutileVisitsThresholdMilli", 0, 0, 1000, |e, v| {
        e.config.futile_visits_threshold_milli = v as u32
    }),
    spin("NNCacheWays", 1, 1, rshogi_dl::cache::MAX_CACHE_WAYS as i64, |e, v| {
        e.cache_ways = v as usize
    }),
];

impl OptionSpec {
    pub(super) fn canonical_name(&self) -> &'static str {
        match self.name {
            "Draw_Ply" => "MaxMovesToDraw",
            "DfPn_Min_Search_Millisecs" => "RootDfpnTimeMillis",
            name => name,
        }
    }

    fn default_text(&self) -> String {
        match self.setting {
            Setting::Spin { default, .. } => default.to_string(),
            Setting::Check { default, .. } => default.to_string(),
            Setting::Text { default, .. } | Setting::Combo { default, .. } => default.to_string(),
        }
    }

    const fn with_spin_parser(mut self, parser: SpinParser) -> Self {
        let Setting::Spin { parse, .. } = &mut self.setting else {
            panic!("spin parser requires a spin option");
        };
        *parse = parser;
        self
    }

    /// `usi` 応答の `option name ` に続く部分。
    pub(super) fn declaration(&self) -> String {
        let name = self.name;
        match self.setting {
            Setting::Spin {
                default, min, max, ..
            } => format!("{name} type spin default {default} min {min} max {max}"),
            Setting::Check { default, .. } => format!("{name} type check default {default}"),
            Setting::Text { default, .. } => format!("{name} type string default {default}"),
            Setting::Combo { default, vars, .. } => {
                let mut line = format!("{name} type combo default {default}");
                for var in vars {
                    line.push_str(" var ");
                    line.push_str(var);
                }
                line
            }
        }
    }

    pub(super) fn apply(&self, engine: &mut Engine, value: &str) -> Result<()> {
        match self.setting {
            Setting::Spin {
                min,
                max,
                parse,
                set,
                ..
            } => {
                let value = parse(value, min, max, self.name)?;
                set(engine, value);
                Ok(())
            }
            Setting::Check { set, .. } => {
                set(engine, value.parse()?);
                Ok(())
            }
            Setting::Text { set, .. } | Setting::Combo { set, .. } => set(engine, value),
        }
    }
}

pub(super) fn advertised() -> impl Iterator<Item = &'static OptionSpec> {
    OPTIONS.iter().filter(|option| option.name == option.canonical_name())
}

pub(super) fn find(name: &str) -> Option<&'static OptionSpec> {
    OPTIONS.iter().find(|option| option.name == name)
}

pub(super) fn unsupported_reason(name: &str) -> Option<&'static str> {
    let reason = match name {
        "ModelArchitecture" => "the model determines its input format",
        "Engine_Name" => "the engine name is fixed",
        "DebugLogFile" => "debug logging is unavailable",
        "DepthLimit" => "a configurable depth limit is unavailable",
        "NumaPolicy" => "NUMA policy selection is unavailable",
        "OwnBook"
        | "USI_OwnBook"
        | "Book_File"
        | "BookFile"
        | "BookDir"
        | "Best_Book_Move"
        | "Min_Book_Score"
        | "Book_Consider_Draw"
        | "Book_Consider_Draw_Depth"
        | "NarrowBook"
        | "ConsiderBookMoveCount"
        | "BookEvalBlackLimit"
        | "BookEvalWhiteLimit"
        | "BookEvalDiff"
        | "BookEvalBlackDiff"
        | "BookEvalWhiteDiff"
        | "BookMoves"
        | "BookIgnoreRate"
        | "BookDepthLimit"
        | "BookDepthBlackLimit"
        | "BookDepthWhiteLimit"
        | "BookOnTheFly"
        | "BookPvMoves"
        | "IgnoreBookPly"
        | "FlippedBook"
        | "Use_Book_Policy" => "opening books are unavailable",
        "Save_Book_Interval"
        | "Make_Book_Sleep"
        | "Use_Interruption"
        | "Book_Eval_Threshold"
        | "Book_Visit_Threshold"
        | "Book_Cutoff"
        | "Book_Temperature"
        | "Book_Merge_File"
        | "Make_Book_Color" => "book generation is unavailable",
        "Random2_Ply"
        | "Random2_Probability"
        | "Random2_Temperature"
        | "Random2_Cutoff"
        | "Random2_Value_Limit" => {
            "Random2 move selection is unavailable; use Random_Ply for opening move selection"
        }
        "Multi_Ponder" => "multi-engine pondering is unavailable",
        _ if name.strip_prefix("Multi_Ponder_Engine").is_some_and(|suffix| {
            matches!(suffix.strip_suffix("_Options").unwrap_or(suffix).as_bytes(), [b'1'..=b'9'])
        }) =>
        {
            "multi-engine pondering is unavailable"
        }
        "EvalDir" => "use a model path relative to the working directory or an absolute path",
        "Mate_Root_Search" => "use RootDfpnNodesLimit to limit df-pn by nodes",
        "C_fpu_reduction" => {
            "use FpuMode=Cumulative and FpuReductionMilli (multiply by 10; the parent mean excludes reservations)"
        }
        "C_fpu_reduction_root" => {
            "use FpuMode=Cumulative and RootFpuReductionMilli (multiply by 10; the parent mean excludes reservations)"
        }
        "Draw_Value_Black" | "Draw_Value_White" | "DrawValueBlack" | "DrawValueWhite" => {
            "draw values are fixed"
        }
        "PV_Mate_Search_Depth" => "use PV_Mate_Search_Nodes to limit df-pn by nodes",
        "GenerateAllLegalMoves" => "legal move generation is fixed",
        "DNN_Cache_Size" => "NNCacheMiB limits memory in MiB instead of positions",
        "Time_Margin" | "Byoyomi_Margin" => "MoveOverhead applies once to the calculated budget",
        "Const_Playout" | "NodesLimit" => "use go nodes for each search",
        "Max_GPU" | "Disabled_GPU" => "Device selects a single device",
        _ if ["DNN_Model", "DNN_Batch_Size", "UCT_Threads"].iter().any(|prefix| {
            matches!(name.strip_prefix(prefix), Some("2" | "3" | "4" | "5" | "6" | "7" | "8"))
        }) =>
        {
            "per-GPU settings are unavailable"
        }
        _ => return None,
    };
    Some(reason)
}

impl Engine {
    pub(super) fn refresh_model_options(&mut self) -> Result<()> {
        use anyhow::Context;

        if !self.load_model_options && self.model_defaults.is_empty() {
            return self.validate_search_options();
        }
        let mut validation = Engine::new()?;
        let mut defaults = Vec::new();
        if self.load_model_options {
            let path = self.model.with_added_extension("ini");
            let contents = match std::fs::read_to_string(&path) {
                Ok(contents) => contents,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(error) => anyhow::bail!("{}: {error}", path.display()),
            };
            let contents = contents.strip_prefix('\u{feff}').unwrap_or(&contents);
            for (index, line) in contents.lines().enumerate() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let location = || format!("{} line {}", path.display(), index + 1);
                let (name, value) = line
                    .split_once('=')
                    .with_context(|| format!("{}: expected name=value", location()))?;
                let name = name.trim();
                let option = find(name).ok_or_else(|| match unsupported_reason(name) {
                    Some(reason) => {
                        anyhow::anyhow!("{}: unsupported option {name}: {reason}", location())
                    }
                    None => anyhow::anyhow!("{}: unknown option {name}", location()),
                })?;
                let key = option.canonical_name();
                ensure!(
                    !matches!(key, "DNN_Model" | "LoadModelOptions"),
                    "{}: {} cannot be set by a model",
                    location(),
                    name
                );
                let value = value.trim();
                option
                    .apply(&mut validation, value)
                    .map_err(|error| anyhow::anyhow!("{}: {}: {error}", location(), option.name))?;
                if !self.explicit_options.contains_key(key) {
                    defaults.push((option.name, value.to_owned()));
                }
            }
        }
        for (option, value) in self.explicit_options.values() {
            option.apply(&mut validation, value)?;
        }
        validation.validate_search_options()?;
        validation
            .model_options()
            .validate_execution(&validation.model_config(), validation.tensorrt_graph)?;
        if self.model_defaults == defaults {
            return Ok(());
        }
        let previous_root_mate = self.root_mate_settings();
        let previous_usage = self.track_time.then_some(self.time_usage);
        for (name, _) in std::mem::take(&mut self.model_defaults) {
            let option = find(name).expect("registered model option");
            if !self.explicit_options.contains_key(option.canonical_name()) {
                option.apply(self, &option.default_text())?;
            }
        }
        for (name, value) in &defaults {
            find(name).expect("validated model option").apply(self, value)?;
            super::output(&format!("info string {name}={value}"));
        }
        if let Some(usage) = previous_usage.filter(|_| self.track_time) {
            self.time_usage = usage;
        }
        self.model_defaults = defaults;
        self.invalidate_runtime(previous_root_mate);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(engine: &Engine) -> String {
        let model = engine.model_config();
        format!(
            "{:?} {:?} {} {} {:?} {} {} {} {} {} {:?} {:?} {} {} {:?} {:?} {} {:?} {} {} {} {} {} {:?} {:?}",
            engine.config,
            model.model_path,
            model.gpu_id,
            model.use_tensorrt,
            model.tensorrt_cache,
            model.batch_size,
            engine.cuda_tf32,
            engine.tensorrt_graph,
            engine.cache_mib,
            engine.overhead,
            engine.display,
            engine.pv_interval,
            engine.visit_limit,
            engine.load_model_options,
            model.gpu_provider,
            engine.cache_storage,
            engine.cache_ways,
            model.tensorrt,
            model.intra_threads,
            engine.inference_slots,
            engine.min_batch,
            engine.pad_to_graph,
            engine.track_time,
            engine.clock,
            (engine.root_mate_nodes, engine.root_mate_ms, engine.root_mate_hash)
        )
    }

    #[test]
    fn declarations_keep_the_published_names_types_ranges_and_order() {
        let declared = advertised().map(OptionSpec::declaration).collect::<Vec<_>>();
        assert_eq!(
            declared,
            [
                "DNN_Model type string default model.onnx",
                "Device type spin default 0 min -1 max 15",
                "CudaTF32 type check default true",
                "TensorRT type check default false",
                "TensorRTGraph type check default false",
                "TensorRTCacheDir type string default <empty>",
                "NNCacheMiB type spin default 0 min 0 max 1024",
                "DNN_Batch_Size type spin default 1 min 1 max 256",
                "TreeMemoryMB type spin default 0 min 0 max 65536",
                "C_init type spin default 150 min 1 max 10000",
                "Softmax_Temperature type spin default 100 min 1 max 10000",
                "MaxMovesToDraw type spin default 512 min 0 max 100000",
                "MoveOverhead type spin default 50 min 0 max 10000",
                "EnteringKingRule type combo default CSARule27 var NoEnteringKing var CSARule24 var CSARule24H var CSARule27 var CSARule27H var TryRule",
                "FpuMode type combo default Fixed var Fixed var Cumulative var Visited",
                "FpuReductionMilli type spin default 270 min 0 max 1000",
                "RootFpuReductionMilli type spin default 0 min 0 max 1000",
                "CpuctLogFactorMilli type spin default 0 min 0 max 100000",
                "C_base type spin default 28288 min 1 max 1000000",
                "CpuctLogAddOne type check default false",
                "RootHasOwnCpuct type check default false",
                "C_init_root type spin default 150 min 1 max 10000",
                "RootCpuctLogFactorMilli type spin default 0 min 0 max 100000",
                "C_base_root type spin default 28288 min 1 max 1000000",
                "RootCpuctLogAddOne type check default false",
                "CpuctStdevScaleMilli type spin default 0 min 0 max 1000",
                "CpuctStdevPriorMilli type spin default 200 min 1 max 1000",
                "CpuctStdevPriorWeightMilli type spin default 2000 min 1 max 100000",
                "StagedExpansion type check default false",
                "RootExpansionTemperature type spin default 100 min 1 max 10000",
                "UCT_Threads type spin default 1 min 1 max 8",
                "Eval_Coef type spin default 600 min 1 max 10000",
                "ScoreFromBestMove type check default false",
                "PV_Interval type spin default 0 min 0 max 2147483647",
                "MultiPV type spin default 1 min 1 max 600",
                "DebugMessage type check default false",
                "Resign_Threshold type spin default 0 min 0 max 1000",
                "UCT_NodeLimit type spin default 10000000 min 0 max 1000000000",
                "LoadModelOptions type check default false",
                "DrawValueMode type combo default Fixed var Fixed var Mover var Root",
                "Draw_Value_Black type spin default 500 min 0 max 1000",
                "Draw_Value_White type spin default 500 min 0 max 1000",
                "DrawValueBlack type spin default 500 min 0 max 1000",
                "DrawValueWhite type spin default 500 min 0 max 1000",
                "HandRepetitionMode type combo default Disabled var Disabled var LeafValue var Proven",
                "TwofoldRepetition type check default false",
                "GenerateAllLegalMoves type check default true",
                "Random_Ply type spin default 0 min 0 max 1000",
                "Random_Temperature type spin default 10000 min 0 max 100000",
                "Random_Temperature_Drop type spin default 1000 min 0 max 100000",
                "Random_Cutoff type spin default 15 min 0 max 1000",
                "Random_Cutoff_Drop type spin default 0 min 0 max 1000",
                "PropagateOutcomeBounds type check default false",
                "CorrectProvenValues type check default false",
                "PreferMateDistance type check default false",
                "BestMoveMode type combo default LowerConfidenceBound var Visits var VisitGatedQ var LowerConfidenceBound",
                "BestQExponent type spin default 40 min 1 max 1000",
                "BestQFloorMilli type spin default 180 min 0 max 1000",
                "BestQStrictExponent type spin default 25 min 1 max 1000",
                "BestQStrictFloorMilli type spin default 325 min 0 max 1000",
                "BestQStrictBelowVisits type spin default 100 min 0 max 1000000",
                "BestLcbSpread type combo default Fixed var Fixed var Measured",
                "BestLcbStdevsMilli type spin default 1960 min 0 max 20000",
                "BestLcbMinVisitsMilli type spin default 150 min 0 max 1000",
                "BestLcbInPV type check default false",
                "VirtualLoss type check default false",
                "GpuProvider type combo default CUDA var CUDA var DirectML",
                "TensorRTCachePerConfiguration type check default false",
                "TensorRTTimingCache type check default false",
                "TensorRTContextMemorySharing type check default false",
                "TensorRTLayerNormFP32 type check default false",
                "InferenceThreads type spin default 1 min 1 max 256",
                "NNCacheStorage type combo default FullPolicy var FullPolicy var LegalMoves",
                "NNMinBatchSize type spin default 1 min 1 max 256",
                "TensorRTPadToGraph type check default false",
                "MoveHorizonTime type check default false",
                "NetworkDelay type spin default 400 min 0 max 10000",
                "NetworkDelay2 type spin default 1400 min 0 max 10000",
                "MinimumThinkingTime type spin default 2000 min 0 max 100000",
                "SlowMover type spin default 100 min 1 max 1000",
                "RoundUpToFullSecond type check default true",
                "VisitLeadEarlyStop type check default false",
                "ExtendCloseSearch type check default false",
                "VisitDistributionInterval type spin default 100 min 1 max 1000000",
                "MinVisitKLGainMicros type spin default 0 min 0 max 1000000",
                "PolicyKLTime type check default false",
                "CompareConvergingLines type check default false",
                "UseTimeHistory type check default false",
                "CountBatchDuplicateMisses type check default false",
                "ImmediateCacheHits type check default false",
                "ImmediateKnownLeaves type check default false",
                "BatchTreePercent type spin default 0 min 0 max 100",
                "PrefetchRows type spin default 0 min 0 max 255",
                "ReuseSubtree type check default false",
                "ReuseSubtreeMaxNodes type spin default 0 min 0 max 2147483647",
                "USI_Ponder type check default false",
                "Stochastic_Ponder type check default false",
                "LeafDfpnNodesLimit type spin default 0 min 0 max 10000",
                "RootMateSearch type check default true",
                "RootDfpnNodesLimit type spin default 0 min 0 max 2147483647",
                "RootDfpnTimeMillis type spin default 300 min 0 max 2147483647",
                "DfPn_Hash type spin default 2048 min 1 max 4096",
                "PV_Mate_Search_Threads type spin default 0 min 0 max 8",
                "PV_Mate_Search_Nodes type spin default 500000 min 1 max 10000000",
                "RootChildMateSearchThreads type spin default 0 min 0 max 8",
                "RootChildMateSearchNodes type spin default 20000 min 1 max 10000000",
                "InferenceSlots type spin default 1 min 1 max 8",
                "LeafMatePlies type combo default 0 var 0 var 1 var 3 var 5",
                "OutgoingVisitStats type check default false",
                "DiscardPendingLeafCollisions type check default false",
                "HistoryWindowRepetition type check default false",
                "MovePathSubtreeReuse type check default false",
                "GraphSearch type check default false",
                "TranspositionStats type check default false",
                "WorkerBatches type spin default 2 min 1 max 2",
                "TensorRTBatchProfiles type string default <empty>",
                "LcbLeadEarlyStop type check default false",
                "FutileVisitsThresholdMilli type spin default 0 min 0 max 1000",
                "NNCacheWays type spin default 1 min 1 max 16",
            ]
        );
    }

    #[test]
    fn tensorrt_batch_profiles_validate_against_the_final_batch_size() -> Result<()> {
        let mut engine = Engine::new()?;
        assert!(engine.model_config().tensorrt_batch_profiles.is_empty());
        engine.option("setoption name TensorRTBatchProfiles value 16,32")?;
        assert!(engine.option("setoption name TensorRTBatchProfiles value 32,32").is_err());
        assert_eq!(engine.model_config().tensorrt_batch_profiles, [16, 32]);
        engine.option("setoption name TensorRT value true")?;
        engine.option("setoption name DNN_Batch_Size value 32")?;
        assert_eq!(
            engine.initialize().unwrap_err().to_string(),
            "TensorRTBatchProfiles bound 32 must be smaller than batch size 32"
        );
        engine.option("setoption name DNN_Batch_Size value 96")?;
        engine.model_options().validate_execution(&engine.model_config(), false)?;
        engine.option("setoption name TensorRTBatchProfiles value <empty>")?;
        assert!(engine.model_config().tensorrt_batch_profiles.is_empty());
        Ok(())
    }

    #[test]
    fn search_options_are_independently_switchable() -> Result<()> {
        let mut engine = Engine::new()?;
        type ConfigFlag = fn(&rshogi_mcts::Config) -> bool;
        let settings: [(&str, ConfigFlag); 7] = [
            ("OutgoingVisitStats", |c| c.outgoing_visit_stats),
            ("DiscardPendingLeafCollisions", |c| c.discard_pending_leaf_collisions),
            ("HistoryWindowRepetition", |c| c.history_window_repetition),
            ("MovePathSubtreeReuse", |c| c.move_path_subtree_reuse),
            ("StagedExpansion", |c| c.staged_expansion),
            ("GraphSearch", |c| c.graph_search),
            ("TranspositionStats", |c| c.transposition_stats),
        ];
        for (name, enabled) in settings {
            assert!(settings.iter().all(|(_, get)| !get(&engine.config)));
            engine.option(&format!("setoption name {name} value true"))?;
            assert!(enabled(&engine.config));
            assert_eq!(settings.iter().filter(|(_, get)| get(&engine.config)).count(), 1);
            engine.option(&format!("setoption name {name} value false"))?;
            assert!(!enabled(&engine.config));
        }
        Ok(())
    }

    #[test]
    fn leaf_mate_plies_accepts_only_supported_depths() -> Result<()> {
        let mut engine = Engine::new()?;
        assert_eq!(engine.config.leaf_mate_plies, 0);
        for plies in [1, 3, 5] {
            engine.option(&format!("setoption name LeafMatePlies value {plies}"))?;
            assert_eq!(engine.config.leaf_mate_plies, plies);
        }
        for invalid in ["-1", "+1", "2", "03", "4", "7", "none"] {
            assert!(
                engine.option(&format!("setoption name LeafMatePlies value {invalid}")).is_err()
            );
            assert_eq!(engine.config.leaf_mate_plies, 5);
        }
        engine.option("setoption name LeafMatePlies value 0")?;
        assert_eq!(engine.config.leaf_mate_plies, 0);
        Ok(())
    }

    #[test]
    fn gui_replays_saved_settings_in_declaration_order() -> Result<()> {
        let mut engine = Engine::new()?;
        for option in advertised() {
            let default = option.default_text();
            let value = match option.name {
                "DNN_Model" => "custom.onnx",
                "DNN_Batch_Size" => "8",
                "WorkerBatches" => "1",
                "InferenceSlots" => "3",
                "Softmax_Temperature" => "174",
                "MaxMovesToDraw" => "345",
                _ => &default,
            };
            engine.command(&format!("setoption name {} value {value}", option.name))?;
        }
        assert_eq!(engine.model, std::path::PathBuf::from("custom.onnx"));
        assert_eq!(engine.config.batch_size, 8);
        assert_eq!(engine.config.worker_batches, 1);
        assert_eq!(engine.inference_slots, 3);
        assert_eq!(engine.config.temperature, 1.74);
        assert_eq!(engine.config.max_game_ply, 345);
        Ok(())
    }

    #[test]
    fn aliases_share_settings_and_last_successful_assignment_wins() -> Result<()> {
        for (alias, name, value, other) in [
            ("Draw_Ply", "MaxMovesToDraw", "0", "1"),
            ("DfPn_Min_Search_Millisecs", "RootDfpnTimeMillis", "100", "300"),
        ] {
            let mut engine = Engine::new()?;
            let mut expected = Engine::new()?;
            engine.option(&format!("setoption name {name} value {other}"))?;
            engine.option(&format!("setoption name {alias} value {value}"))?;
            expected.option(&format!("setoption name {name} value {value}"))?;
            assert_eq!(settings(&engine), settings(&expected));
            assert!(engine.option(&format!("setoption name {alias} value -1")).is_err());
            assert_eq!(settings(&engine), settings(&expected));
            engine.option(&format!("setoption name {name} value {other}"))?;
            expected.option(&format!("setoption name {name} value {other}"))?;
            assert_eq!(settings(&engine), settings(&expected));
        }
        let mut engine = Engine::new()?;
        assert_eq!(
            engine
                .option("setoption name Mate_Root_Search value 33")
                .unwrap_err()
                .to_string(),
            "unsupported option Mate_Root_Search: use RootDfpnNodesLimit to limit df-pn by nodes"
        );
        Ok(())
    }

    #[test]
    fn draw_ply_zero_uses_the_hundred_thousand_ply_limit() -> Result<()> {
        let mut engine = Engine::new()?;
        for name in ["Draw_Ply", "MaxMovesToDraw"] {
            for (value, expected) in [(1, 1), (0, 100_000), (100_000, 100_000)] {
                engine.option(&format!("setoption name {name} value {value}"))?;
                assert_eq!(engine.config.max_game_ply, expected);
            }
        }
        Ok(())
    }

    #[test]
    fn model_defaults_follow_the_model_and_respect_explicit_settings() -> Result<()> {
        let mut engine = Engine::new()?;
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
        let model =
            std::env::temp_dir().join(format!("rshogi-{}-{unique}.onnx", std::process::id()));
        engine.option(&format!("setoption name DNN_Model value {}", model.display()))?;
        let ini = model.with_added_extension("ini");
        let contents = concat!(
            "\u{feff}# model defaults\n",
            "DNN_Batch_Size=4\nDraw_Ply=0\n",
            "Softmax_Temperature=174\nC_init=144\nC_init_root=116\n",
            "C_base=30000\nC_base_root=25617\nEval_Coef=285\n",
        );
        std::fs::write(&ini, contents)?;
        let initial = settings(&engine);
        engine.refresh_model_options()?;
        assert_eq!(settings(&engine), initial);
        engine.option("setoption name DNN_Batch_Size value 1")?;
        engine.option("setoption name LoadModelOptions value true")?;
        engine.refresh_model_options()?;
        assert_eq!(engine.config.batch_size, 1);
        assert_eq!(engine.config.max_game_ply, 100_000);
        assert_eq!(engine.display.coefficient, 285.0);
        assert_eq!(engine.config.temperature, 1.74);
        assert_eq!(engine.config.cpuct, 1.44);
        assert_eq!(engine.config.root_cpuct, 1.16);
        assert_eq!(engine.config.cpuct_log.base, 30_000);
        assert_eq!(engine.config.root_cpuct_log.base, 25_617);
        std::fs::write(&ini, format!("{contents}UseTimeHistory=true\n"))?;
        engine.refresh_model_options()?;
        let go = crate::Go::parse("go btime 30000")?;
        let initial_time = engine.search_limits(&go).limits.time.unwrap();
        engine.time_usage.record(initial_time, initial_time / 2);
        let corrected_time = engine.search_limits(&go).limits.time.unwrap();
        assert!(corrected_time > initial_time);
        std::fs::write(&ini, format!("{contents}UseTimeHistory=true\nMultiPV=2\n"))?;
        engine.refresh_model_options()?;
        assert_eq!(engine.search_limits(&go).limits.time, Some(corrected_time));
        engine.option("setoption name MaxMovesToDraw value 42")?;
        for line in [
            "Unknown=1",
            "DNN_Batch_Size=257",
            "DebugMessage=invalid",
            "DNN_Model=x",
            "LoadModelOptions=false",
            "bad line",
        ] {
            std::fs::write(&ini, format!("Eval_Coef=300\n{line}"))?;
            assert!(engine.command("isready").unwrap_err().to_string().contains("line 2"));
            assert_eq!(engine.display.coefficient, 285.0);
        }
        let other = model.with_extension("other.onnx");
        engine.option(&format!("setoption name DNN_Model value {}", other.display()))?;
        engine.refresh_model_options()?;
        assert_eq!(engine.display.coefficient, 600.0);
        assert_eq!(engine.config.max_game_ply, 42);
        std::fs::write(&ini, contents)?;
        engine.option(&format!("setoption name DNN_Model value {}", model.display()))?;
        engine.refresh_model_options()?;
        assert_eq!(engine.display.coefficient, 285.0);
        assert_eq!(engine.config.max_game_ply, 42);
        engine.option("setoption name LoadModelOptions value false")?;
        engine.refresh_model_options()?;
        assert_eq!(engine.display.coefficient, 600.0);
        assert_eq!(engine.config.max_game_ply, 42);
        std::fs::remove_file(ini)?;
        Ok(())
    }

    #[test]
    fn former_names_are_unknown_to_usi_and_model_options() -> Result<()> {
        let mut engine = Engine::new()?;
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
        engine.model =
            std::env::temp_dir().join(format!("rshogi-{}-{unique}.onnx", std::process::id()));
        engine.option("setoption name LoadModelOptions value true")?;
        let ini = engine.model.with_added_extension("ini");
        let initial = settings(&engine);
        for name in [
            "ModelFile",
            "NNBatchSize",
            "Threads",
            "MaxGamePly",
            "PolicyTemperatureMilli",
            "CpuctMilli",
            "RootCpuctMilli",
            "CpuctLogBase",
            "RootCpuctLogBase",
        ] {
            let unknown = format!("unknown option {name}");
            assert_eq!(
                engine
                    .option(&format!("setoption name {name} value 1"))
                    .unwrap_err()
                    .to_string(),
                unknown
            );
            std::fs::write(&ini, format!("{name}=1"))?;
            let error = engine.refresh_model_options().unwrap_err();
            std::fs::remove_file(&ini)?;
            assert_eq!(error.to_string(), format!("{} line 1: {unknown}", ini.display()));
            assert_eq!(settings(&engine), initial);
        }
        Ok(())
    }

    #[test]
    fn invalid_model_option_combinations_preserve_the_previous_settings() -> Result<()> {
        let mut engine = Engine::new()?;
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
        engine.model =
            std::env::temp_dir().join(format!("selection-{}-{unique}.onnx", std::process::id()));
        let ini = engine.model.with_added_extension("ini");
        engine.option("setoption name LoadModelOptions value true")?;
        std::fs::write(&ini, "BestMoveMode=VisitGatedQ\nMultiPV=3")?;
        engine.refresh_model_options()?;
        let previous = settings(&engine);
        let defaults = engine.model_defaults.clone();
        for (contents, error) in [
            (
                "MultiPV=2\nBestMoveMode=VisitGatedQ\nVisitLeadEarlyStop=true",
                "VisitGatedQ best move selection is incompatible with VisitLeadEarlyStop",
            ),
            (
                "MultiPV=2\nBestMoveMode=Visits\nLcbLeadEarlyStop=true",
                "Visits best move selection is incompatible with LcbLeadEarlyStop",
            ),
            (
                "MultiPV=2\nNNMinBatchSize=3",
                "NNMinBatchSize must be between 1 and DNN_Batch_Size",
            ),
            ("MultiPV=2\nInferenceSlots=2", "InferenceSlots > 1 requires DNN_Batch_Size > 1"),
        ] {
            std::fs::write(&ini, contents)?;
            assert_eq!(engine.command("isready").unwrap_err().to_string(), error);
            assert_eq!(settings(&engine), previous);
            assert_eq!(engine.model_defaults, defaults);
        }
        engine.option("setoption name BestMoveMode value VisitGatedQ")?;
        std::fs::write(&ini, "BestMoveMode=Visits\nVisitLeadEarlyStop=true")?;
        assert!(engine.refresh_model_options().is_err());
        assert_eq!(settings(&engine), previous);
        engine.option("setoption name VisitLeadEarlyStop value false")?;
        engine.refresh_model_options()?;
        assert_eq!(engine.config.best_move_mode, BestMoveMode::VisitGatedQ);
        assert!(!engine.clock.early_stop);
        assert_eq!(engine.display.multi_pv, 1);
        std::fs::remove_file(ini)?;
        Ok(())
    }

    #[test]
    fn inference_slot_combinations_are_validated_before_model_loading() -> Result<()> {
        let mut engine = Engine::new()?;
        assert_eq!(engine.inference_slots, 1);
        engine.option("setoption name InferenceSlots value 2")?;
        for command in ["isready", "go nodes 1"] {
            assert_eq!(
                engine.command(command).unwrap_err().to_string(),
                "InferenceSlots > 1 requires DNN_Batch_Size > 1"
            );
        }
        engine.option("setoption name DNN_Batch_Size value 8")?;
        engine.option("setoption name TensorRT value true")?;
        engine.option("setoption name TensorRTGraph value true")?;
        engine.validate_search_options()?;
        Ok(())
    }

    #[test]
    fn value_based_best_moves_and_visit_lead_are_rejected_before_model_loading() -> Result<()> {
        for mode in ["VisitGatedQ", "LowerConfidenceBound"] {
            let mut engine = Engine::new()?;
            engine.option(&format!("setoption name BestMoveMode value {mode}"))?;
            engine.option("setoption name VisitLeadEarlyStop value true")?;
            assert_eq!(
                engine.command("isready").unwrap_err().to_string(),
                format!("{mode} best move selection is incompatible with VisitLeadEarlyStop")
            );
        }
        let mut engine = Engine::new()?;
        engine.option("setoption name VisitLeadEarlyStop value true")?;
        assert_eq!(
            engine.command("isready").unwrap_err().to_string(),
            "LowerConfidenceBound best move selection is incompatible with VisitLeadEarlyStop"
        );
        engine.option("setoption name BestMoveMode value Visits")?;
        engine.validate_search_options()?;
        Ok(())
    }

    #[test]
    fn lcb_lead_stop_requires_lower_confidence_bound_selection() -> Result<()> {
        for mode in ["Visits", "VisitGatedQ"] {
            let mut engine = Engine::new()?;
            engine.option(&format!("setoption name BestMoveMode value {mode}"))?;
            engine.option("setoption name LcbLeadEarlyStop value true")?;
            for command in ["isready", "go nodes 1"] {
                assert_eq!(
                    engine.command(command).unwrap_err().to_string(),
                    format!("{mode} best move selection is incompatible with LcbLeadEarlyStop")
                );
            }
        }
        let mut engine = Engine::new()?;
        engine.option("setoption name LcbLeadEarlyStop value true")?;
        engine.option("setoption name FutileVisitsThresholdMilli value 500")?;
        engine.validate_search_options()?;
        assert!(engine.clock.lcb_early_stop);
        assert_eq!(engine.config.futile_visits_threshold_milli, 500);
        engine.option("setoption name FutileVisitsThresholdMilli value 0")?;
        assert_eq!(engine.config.futile_visits_threshold_milli, 0);
        Ok(())
    }

    #[test]
    fn prefetch_rows_are_validated_before_model_loading() -> Result<()> {
        let mut engine = Engine::new()?;
        assert_eq!(engine.config.prefetch_rows, 0);
        for (name, value) in [("DNN_Batch_Size", "8"), ("PrefetchRows", "4")] {
            engine.option(&format!("setoption name {name} value {value}"))?;
        }
        assert_eq!(
            engine.command("isready").unwrap_err().to_string(),
            "PrefetchRows requires UCT_Threads > 1"
        );
        for (name, value) in [("UCT_Threads", "2"), ("InferenceSlots", "2")] {
            engine.option(&format!("setoption name {name} value {value}"))?;
        }
        assert_eq!(
            engine.command("isready").unwrap_err().to_string(),
            "PrefetchRows requires NNCacheMiB > 0"
        );
        engine.option("setoption name NNCacheMiB value 1")?;
        engine.validate_search_options()?;
        engine.option("setoption name PrefetchRows value 8")?;
        assert_eq!(
            engine.command("isready").unwrap_err().to_string(),
            "PrefetchRows must be less than DNN_Batch_Size"
        );
        Ok(())
    }

    #[test]
    fn names_are_unique() {
        for (index, option) in OPTIONS.iter().enumerate() {
            assert!(OPTIONS[..index].iter().all(|earlier| earlier.name != option.name));
        }
    }

    #[test]
    fn declared_defaults_match_the_initial_engine_settings() -> Result<()> {
        let engine = Engine::new()?;
        assert_eq!(engine.config.cpuct, 1.5);
        assert_eq!(engine.config.root_cpuct, 1.5);
        assert_eq!(engine.config.temperature, 1.0);
        assert_eq!(engine.config.max_game_ply, 512);
        assert_eq!(engine.config.cpuct_log.base, 28_288);
        assert_eq!(engine.config.root_cpuct_log.base, 28_288);
        let initial = settings(&engine);
        for option in OPTIONS {
            let mut engine = Engine::new()?;
            engine.option(&format!(
                "setoption name {} value {}",
                option.name,
                option.default_text()
            ))?;
            assert_eq!(settings(&engine), initial, "{}", option.name);
        }
        Ok(())
    }

    #[test]
    fn spin_limits_are_accepted_and_their_neighbours_rejected() -> Result<()> {
        let digit = "invalid digit found in string";
        let empty = "cannot parse integer from empty string";
        let overflow = "number too large to fit in target type";
        for (name, min, max, type_max, label) in [
            ("Device", -1, 15, i32::MAX as u128, "Device"),
            ("NNCacheMiB", 0, 1024, usize::MAX as u128, "NNCacheMiB"),
            ("NNMinBatchSize", 1, 256, usize::MAX as u128, "NNMinBatchSize"),
            ("InferenceThreads", 1, 256, usize::MAX as u128, "InferenceThreads"),
            ("InferenceSlots", 1, 8, usize::MAX as u128, "InferenceSlots"),
            ("DNN_Batch_Size", 1, 256, usize::MAX as u128, "DNN_Batch_Size"),
            ("TreeMemoryMB", 0, 65536, usize::MAX as u128, "TreeMemoryMB"),
            ("C_init", 1, 10000, u32::MAX as u128, "C_init"),
            ("C_init_root", 1, 10000, i64::MAX as u128, "C_init_root"),
            ("C_base", 1, 1000000, i64::MAX as u128, "C_base"),
            ("C_base_root", 1, 1000000, i64::MAX as u128, "C_base_root"),
            ("Softmax_Temperature", 1, 10000, u32::MAX as u128, "Softmax_Temperature"),
            ("MaxMovesToDraw", 0, 100000, i64::MAX as u128, "MaxMovesToDraw"),
            ("MoveOverhead", 0, 10000, u64::MAX as u128, "MoveOverhead"),
        ] {
            let range_error = format!("invalid {label}");
            let below = if min == 0 && name != "MaxMovesToDraw" {
                digit
            } else {
                &range_error
            };
            let mut engine = Engine::new()?;
            engine.option(&format!("setoption name {name} value {min}"))?;
            engine.option(&format!("setoption name {name} value {max}"))?;
            let accepted = settings(&engine);
            for (value, message) in [
                ((min - 1).to_string(), below),
                ((max + 1).to_string(), range_error.as_str()),
                (type_max.to_string(), range_error.as_str()),
                ((type_max + 1).to_string(), overflow),
                ("abc".into(), digit),
                (String::new(), empty),
            ] {
                let error =
                    engine.option(&format!("setoption name {name} value {value}")).unwrap_err();
                assert_eq!(error.to_string(), message, "{name} {value:?}");
                assert_eq!(settings(&engine), accepted, "{name} {value:?}");
            }
        }
        for name in [
            "InferenceThreads",
            "NNMinBatchSize",
            "NNCacheMiB",
            "DNN_Batch_Size",
            "TreeMemoryMB",
            "C_init",
            "Softmax_Temperature",
            "MoveOverhead",
        ] {
            let mut engine = Engine::new()?;
            let initial = settings(&engine);
            let error = engine.option(&format!("setoption name {name} value -0")).unwrap_err();
            assert_eq!(error.to_string(), digit, "{name}");
            assert_eq!(settings(&engine), initial, "{name}");
        }
        Ok(())
    }

    #[test]
    fn draw_value_options_accept_only_per_mille_values() -> Result<()> {
        let mut engine = Engine::new()?;
        for name in [
            "Draw_Value_Black",
            "Draw_Value_White",
            "DrawValueBlack",
            "DrawValueWhite",
        ] {
            let option = find(name).unwrap();
            option.apply(&mut engine, "0")?;
            option.apply(&mut engine, "1000")?;
            let accepted = settings(&engine);
            for value in ["-1", "1001"] {
                assert_eq!(
                    option.apply(&mut engine, value).unwrap_err().to_string(),
                    format!("invalid {name}")
                );
                assert_eq!(settings(&engine), accepted);
            }
        }
        Ok(())
    }

    #[test]
    fn combo_accepts_exactly_its_declared_choices() -> Result<()> {
        for option in OPTIONS {
            let Setting::Combo { vars, .. } = option.setting else {
                continue;
            };
            let name = option.name;
            let mut engine = Engine::new()?;
            let mut seen = Vec::new();
            for var in vars {
                engine.option(&format!("setoption name {name} value {var}"))?;
                let applied = settings(&engine);
                assert!(!seen.contains(&applied), "{name} {var}");
                let rejected = [var.to_lowercase(), format!("{var} "), String::new()];
                for rejected in rejected.iter().filter(|text| !vars.contains(&text.as_str())) {
                    assert!(
                        engine.option(&format!("setoption name {name} value {rejected}")).is_err(),
                        "{name} {rejected:?}"
                    );
                    assert_eq!(settings(&engine), applied, "{name} {rejected:?}");
                }
                seen.push(applied);
            }
        }
        Ok(())
    }

    #[test]
    fn every_option_value_reaches_its_setting() -> Result<()> {
        let mut engine = Engine::new()?;
        for (name, value) in [
            ("DrawValueMode", "Mover"),
            ("Draw_Value_Black", "125"),
            ("Draw_Value_White", "250"),
            ("DrawValueBlack", "375"),
            ("DrawValueWhite", "750"),
            ("HandRepetitionMode", "LeafValue"),
            ("TwofoldRepetition", "true"),
            ("GenerateAllLegalMoves", "false"),
            ("VirtualLoss", "true"),
            ("FpuMode", "Visited"),
            ("FpuReductionMilli", "1000"),
            ("RootFpuReductionMilli", "1000"),
            ("CpuctLogFactorMilli", "100000"),
            ("C_base", "1000000"),
            ("CpuctLogAddOne", "true"),
            ("RootHasOwnCpuct", "true"),
            ("C_init_root", "10000"),
            ("RootCpuctLogFactorMilli", "100000"),
            ("C_base_root", "1000000"),
            ("RootCpuctLogAddOne", "true"),
            ("CpuctStdevScaleMilli", "1000"),
            ("CpuctStdevPriorMilli", "1000"),
            ("CpuctStdevPriorWeightMilli", "100000"),
            ("RootExpansionTemperature", "250"),
            ("DNN_Model", "dir with space/net.onnx"),
            ("Device", "-1"),
            ("CudaTF32", "false"),
            ("TensorRT", "true"),
            ("TensorRTGraph", "true"),
            ("TensorRTCacheDir", "cache dir"),
            ("NNCacheMiB", "1024"),
            ("DNN_Batch_Size", "256"),
            ("InferenceSlots", "4"),
            ("TreeMemoryMB", "1024"),
            ("C_init", "10000"),
            ("Softmax_Temperature", "1"),
            ("MaxMovesToDraw", "100000"),
            ("LeafDfpnNodesLimit", "40"),
            ("MoveOverhead", "10000"),
            ("MoveHorizonTime", "true"),
            ("NetworkDelay", "500"),
            ("NetworkDelay2", "1500"),
            ("MinimumThinkingTime", "25"),
            ("SlowMover", "80"),
            ("RoundUpToFullSecond", "false"),
            ("VisitLeadEarlyStop", "true"),
            ("ExtendCloseSearch", "true"),
            ("UseTimeHistory", "true"),
            ("CountBatchDuplicateMisses", "true"),
            ("ImmediateCacheHits", "true"),
            ("ImmediateKnownLeaves", "true"),
            ("BatchTreePercent", "50"),
            ("PrefetchRows", "8"),
            ("VisitDistributionInterval", "25"),
            ("MinVisitKLGainMicros", "1000"),
            ("PolicyKLTime", "true"),
            ("CompareConvergingLines", "true"),
            ("EnteringKingRule", "TryRule"),
            ("UCT_Threads", "1"),
        ] {
            engine.option(&format!("setoption name {name} value {value}"))?;
        }
        let model = engine.model_config();
        assert_eq!(model.model_path, std::path::PathBuf::from("dir with space/net.onnx"));
        assert_eq!(model.gpu_id, -1);
        assert!(model.use_tensorrt);
        assert_eq!(model.tensorrt_cache, Some("cache dir".into()));
        assert_eq!(model.batch_size, 256);
        assert!(!engine.cuda_tf32);
        assert!(engine.tensorrt_graph);
        assert_eq!(engine.cache_mib, 1024);
        assert_eq!(engine.overhead, 10000);
        assert!(engine.clock.use_move_horizon);
        assert_eq!(engine.clock.timing.network_delay, 500);
        assert_eq!(engine.clock.timing.network_delay2, 1500);
        assert_eq!(engine.clock.timing.minimum_thinking_time, 25);
        assert_eq!(engine.clock.timing.slow_mover, 80);
        assert!(!engine.clock.timing.round_up_to_full_second);
        assert!(engine.clock.early_stop && engine.clock.extend);
        assert!(engine.track_time && engine.clock.compare_converging_lines);
        assert!(engine.count_duplicate_misses);
        assert_eq!(engine.config.batch_tree_percent, 50);
        assert_eq!(engine.config.prefetch_rows, 8);
        assert!(engine.config.immediate_cache_hits);
        assert!(engine.config.immediate_known_leaves);
        assert!(engine.clock.distribution.scale_time);
        assert_eq!(engine.clock.distribution.interval, 25);
        assert_eq!(engine.clock.distribution.min_gain, 0.001);
        assert_eq!(engine.config.batch_size, 256);
        assert_eq!(engine.config.tree_memory_mb, 1024);
        assert_eq!(engine.config.draw_value_mode, DrawValueMode::Mover);
        assert_eq!(engine.config.mover_draw_values, [0.125, 0.25]);
        assert_eq!(engine.config.root_draw_values, [0.375, 0.75]);
        assert_eq!(engine.config.hand_repetition, HandRepetitionMode::LeafValue);
        assert!(engine.config.twofold_repetition);
        assert!(!engine.config.generate_all_legal_moves);
        assert!(engine.config.virtual_loss);
        assert_eq!(engine.config.fpu_mode, FpuMode::Visited);
        assert_eq!(engine.config.root_expansion_temperature, 2.5);
        assert_eq!(engine.config.fpu_reduction, 1.0);
        assert_eq!(engine.config.root_fpu_reduction, 1.0);
        assert_eq!(engine.config.cpuct_log.factor, 100.0);
        assert_eq!(engine.config.cpuct_log.base, 1000000);
        assert!(engine.config.cpuct_log.add_one);
        assert!(engine.config.root_has_own_cpuct);
        assert_eq!(engine.config.root_cpuct, 100.0);
        assert_eq!(engine.config.root_cpuct_log.factor, 100.0);
        assert_eq!(engine.config.root_cpuct_log.base, 1000000);
        assert!(engine.config.root_cpuct_log.add_one);
        assert_eq!(engine.config.stdev_scale, 1.0);
        assert_eq!(engine.config.stdev_prior, 1.0);
        assert_eq!(engine.config.stdev_prior_weight, 100.0);
        assert_eq!(engine.config.cpuct, 100.0);
        assert_eq!(engine.config.temperature, 0.01);
        assert_eq!(engine.config.max_game_ply, 100000);
        assert_eq!(engine.config.leaf_dfpn_nodes_limit, 40);
        assert_eq!(engine.config.entering_king_rule, EnteringKingRule::TryRule);
        Ok(())
    }

    #[test]
    fn rejected_values_and_unknown_names_keep_the_settings() -> Result<()> {
        let mut engine = Engine::new()?;
        let initial = settings(&engine);
        for (command, message) in [
            ("setoption name FpuMode value Other", "invalid FpuMode"),
            ("setoption name DNN_Model", "empty DNN_Model"),
            ("setoption name EnteringKingRule value Rule27", "invalid EnteringKingRule"),
            ("setoption name UCT_Threads value 9", "invalid UCT_Threads"),
            ("setoption name WorkerBatches value 0", "invalid WorkerBatches"),
            ("setoption name WorkerBatches value 3", "invalid WorkerBatches"),
            ("setoption name Hash value 16", "unknown option Hash"),
            ("setoption Device value 1", "expected option name"),
        ] {
            assert_eq!(engine.option(command).unwrap_err().to_string(), message);
            assert_eq!(settings(&engine), initial, "{command}");
        }
        assert!(engine.option("setoption name CudaTF32 value 1").is_err());
        assert_eq!(settings(&engine), initial);
        Ok(())
    }
}
