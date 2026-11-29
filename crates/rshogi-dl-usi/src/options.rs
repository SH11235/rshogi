//! USI オプションの定義。`usi` の応答と `setoption` の解釈はどちらも [`OPTIONS`] から引く。

use anyhow::{Result, ensure};
use rshogi_core::types::EnteringKingRule;

use super::Engine;
use rshogi_mcts::{DrawValueMode, FpuMode, HandRepetitionMode};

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

/// 並び順が `usi` 応答の出力順になる。
pub(super) const OPTIONS: &[OptionSpec] = &[
    text("ModelFile", "model.onnx", |engine, value| {
        ensure!(!value.is_empty(), "empty ModelFile");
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
    spin("NNBatchSize", 1, 1, 256, |engine, value| {
        engine.config.batch_size = value as usize
    })
    .with_spin_parser(parse_spin::<usize>),
    spin("TreeMemoryMB", 16, 1, 1024, |engine, value| {
        engine.config.tree_memory_mb = value as usize;
    })
    .with_spin_parser(parse_spin::<usize>),
    spin("CpuctMilli", 1500, 1, 100_000, |engine, value| {
        engine.config.cpuct = value as f32 / 1000.0;
    })
    .with_spin_parser(parse_spin::<u32>),
    spin("PolicyTemperatureMilli", 1000, 1, 100_000, |engine, value| {
        engine.config.temperature = value as f32 / 1000.0;
    })
    .with_spin_parser(|value, min, max, _| parse_spin::<u32>(value, min, max, "temperature")),
    spin("MaxGamePly", 512, 1, 100_000, |engine, value| {
        engine.config.max_game_ply = value as i32
    })
    .with_spin_parser(parse_spin::<i32>),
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
    spin("CpuctLogBase", 28288, 1, 1000000, |engine, value| {
        engine.config.cpuct_log.base = value as u32
    }),
    check("CpuctLogAddOne", false, |engine, value| engine.config.cpuct_log.add_one = value),
    check("RootHasOwnCpuct", false, |engine, value| {
        engine.config.root_has_own_cpuct = value
    }),
    spin("RootCpuctMilli", 1500, 1, 100000, |engine, value| {
        engine.config.root_cpuct = value as f32 / 1000.0
    }),
    spin("RootCpuctLogFactorMilli", 0, 0, 100000, |engine, value| {
        engine.config.root_cpuct_log.factor = value as f32 / 1000.0
    }),
    spin("RootCpuctLogBase", 28288, 1, 1000000, |engine, value| {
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
    check("VirtualLoss", false, |engine, value| engine.config.virtual_loss = value),
    spin("Threads", 1, 1, 1, |_, _| {}).with_spin_parser(|value, _, _, _| {
        ensure!(value == "1", "only one search worker is supported");
        Ok(1)
    }),
];

impl OptionSpec {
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

pub(super) fn find(name: &str) -> Option<&'static OptionSpec> {
    OPTIONS.iter().find(|option| option.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(engine: &Engine) -> String {
        let model = engine.model_config();
        format!(
            "{:?} {:?} {} {} {:?} {} {} {} {} {}",
            engine.config,
            model.model_path,
            model.gpu_id,
            model.use_tensorrt,
            model.tensorrt_cache,
            model.batch_size,
            engine.cuda_tf32,
            engine.tensorrt_graph,
            engine.cache_mib,
            engine.overhead
        )
    }

    fn default_text(option: &OptionSpec) -> String {
        match option.setting {
            Setting::Spin { default, .. } => default.to_string(),
            Setting::Check { default, .. } => default.to_string(),
            Setting::Text { default, .. } | Setting::Combo { default, .. } => default.to_string(),
        }
    }

    #[test]
    fn declarations_keep_the_published_names_types_ranges_and_order() {
        let declared = OPTIONS.iter().map(OptionSpec::declaration).collect::<Vec<_>>();
        assert_eq!(
            declared,
            [
                "ModelFile type string default model.onnx",
                "Device type spin default 0 min -1 max 15",
                "CudaTF32 type check default true",
                "TensorRT type check default false",
                "TensorRTGraph type check default false",
                "TensorRTCacheDir type string default <empty>",
                "NNCacheMiB type spin default 0 min 0 max 1024",
                "NNBatchSize type spin default 1 min 1 max 256",
                "TreeMemoryMB type spin default 16 min 1 max 1024",
                "CpuctMilli type spin default 1500 min 1 max 100000",
                "PolicyTemperatureMilli type spin default 1000 min 1 max 100000",
                "MaxGamePly type spin default 512 min 1 max 100000",
                "MoveOverhead type spin default 50 min 0 max 10000",
                "EnteringKingRule type combo default CSARule27 var NoEnteringKing var CSARule24 var CSARule24H var CSARule27 var CSARule27H var TryRule",
                "FpuMode type combo default Fixed var Fixed var Cumulative var Visited",
                "FpuReductionMilli type spin default 270 min 0 max 1000",
                "RootFpuReductionMilli type spin default 0 min 0 max 1000",
                "CpuctLogFactorMilli type spin default 0 min 0 max 100000",
                "CpuctLogBase type spin default 28288 min 1 max 1000000",
                "CpuctLogAddOne type check default false",
                "RootHasOwnCpuct type check default false",
                "RootCpuctMilli type spin default 1500 min 1 max 100000",
                "RootCpuctLogFactorMilli type spin default 0 min 0 max 100000",
                "RootCpuctLogBase type spin default 28288 min 1 max 1000000",
                "RootCpuctLogAddOne type check default false",
                "CpuctStdevScaleMilli type spin default 0 min 0 max 1000",
                "CpuctStdevPriorMilli type spin default 200 min 1 max 1000",
                "CpuctStdevPriorWeightMilli type spin default 2000 min 1 max 100000",
                "DrawValueMode type combo default Fixed var Fixed var Mover var Root",
                "Draw_Value_Black type spin default 500 min 0 max 1000",
                "Draw_Value_White type spin default 500 min 0 max 1000",
                "DrawValueBlack type spin default 500 min 0 max 1000",
                "DrawValueWhite type spin default 500 min 0 max 1000",
                "HandRepetitionMode type combo default Disabled var Disabled var LeafValue var Proven",
                "TwofoldRepetition type check default false",
                "GenerateAllLegalMoves type check default true",
                "VirtualLoss type check default false",
                "Threads type spin default 1 min 1 max 1",
            ]
        );
    }

    #[test]
    fn names_are_unique() {
        for (index, option) in OPTIONS.iter().enumerate() {
            assert!(OPTIONS[..index].iter().all(|earlier| earlier.name != option.name));
        }
    }

    #[test]
    fn declared_defaults_match_the_initial_engine_settings() -> Result<()> {
        let initial = settings(&Engine::new()?);
        for option in OPTIONS {
            let mut engine = Engine::new()?;
            engine.option(&format!(
                "setoption name {} value {}",
                option.name,
                default_text(option)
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
            ("NNBatchSize", 1, 256, usize::MAX as u128, "NNBatchSize"),
            ("TreeMemoryMB", 1, 1024, usize::MAX as u128, "TreeMemoryMB"),
            ("CpuctMilli", 1, 100000, u32::MAX as u128, "CpuctMilli"),
            ("PolicyTemperatureMilli", 1, 100000, u32::MAX as u128, "temperature"),
            ("MaxGamePly", 1, 100000, i32::MAX as u128, "MaxGamePly"),
            ("MoveOverhead", 0, 10000, u64::MAX as u128, "MoveOverhead"),
        ] {
            let range_error = format!("invalid {label}");
            let below = if min == 0 { digit } else { &range_error };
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
            "NNCacheMiB",
            "NNBatchSize",
            "TreeMemoryMB",
            "CpuctMilli",
            "PolicyTemperatureMilli",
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
                for rejected in [var.to_lowercase(), format!("{var} "), String::new()] {
                    assert!(
                        engine.option(&format!("setoption name {name} value {rejected}")).is_err()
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
            ("CpuctLogBase", "1000000"),
            ("CpuctLogAddOne", "true"),
            ("RootHasOwnCpuct", "true"),
            ("RootCpuctMilli", "100000"),
            ("RootCpuctLogFactorMilli", "100000"),
            ("RootCpuctLogBase", "1000000"),
            ("RootCpuctLogAddOne", "true"),
            ("CpuctStdevScaleMilli", "1000"),
            ("CpuctStdevPriorMilli", "1000"),
            ("CpuctStdevPriorWeightMilli", "100000"),
            ("ModelFile", "dir with space/net.onnx"),
            ("Device", "-1"),
            ("CudaTF32", "false"),
            ("TensorRT", "true"),
            ("TensorRTGraph", "true"),
            ("TensorRTCacheDir", "cache dir"),
            ("NNCacheMiB", "1024"),
            ("NNBatchSize", "256"),
            ("TreeMemoryMB", "1024"),
            ("CpuctMilli", "100000"),
            ("PolicyTemperatureMilli", "1"),
            ("MaxGamePly", "100000"),
            ("MoveOverhead", "10000"),
            ("EnteringKingRule", "TryRule"),
            ("Threads", "1"),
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
        assert_eq!(engine.config.temperature, 0.001);
        assert_eq!(engine.config.max_game_ply, 100000);
        assert_eq!(engine.config.entering_king_rule, EnteringKingRule::TryRule);
        Ok(())
    }

    #[test]
    fn rejected_values_and_unknown_names_keep_the_settings() -> Result<()> {
        let mut engine = Engine::new()?;
        let initial = settings(&engine);
        for (command, message) in [
            ("setoption name FpuMode value Other", "invalid FpuMode"),
            ("setoption name ModelFile", "empty ModelFile"),
            ("setoption name EnteringKingRule value Rule27", "invalid EnteringKingRule"),
            ("setoption name Threads value 2", "only one search worker is supported"),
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
