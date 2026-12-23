//! Dialogs for local commands. No model request is made to pick an option.
use super::*;
use crate::style::{fit, single};

pub(crate) async fn theme(arg: &str) -> Result<Option<Ui>> {
    let choice;
    let arg = if arg.is_empty() && tui::active() {
        let current = match crate::config::appearance()?.0 {
            Theme::Auto => "auto",
            Theme::Dark => "dark",
            Theme::Light => "light",
        };
        choice = tui::fixed_pick(
            "Theme",
            "",
            vec![
                ("auto".into(), "follow terminal background".into()),
                ("dark".into(), "dark background".into()),
                ("light".into(), "light background".into()),
            ],
            current,
        )
        .await?;
        let Some(name) = choice.as_deref() else {
            return Ok(None);
        };
        name
    } else {
        arg
    };
    let theme = match arg {
        "light" => Theme::Light,
        "dark" => Theme::Dark,
        "auto" => Theme::Auto,
        _ => bail!("usage: /theme auto|dark|light"),
    };
    crate::config::save_preference("theme", arg.into())?;
    let ui = Ui::new(theme);
    ui.notice(&format!("Theme: {arg} · saved"));
    Ok(Some(ui))
}

pub(super) async fn mcp(arg: &str) -> Result<()> {
    use crate::extensions::mcp;
    let mut args = arg.split_whitespace();
    let server = if let Some(name) = args.next() {
        name.to_owned()
    } else if tui::active() {
        let servers = crate::config::servers()?;
        if servers.is_empty() {
            tui::line!("  No MCP servers · novi mcp add NAME -- COMMAND or --url URL");
            return Ok(());
        }
        let rows = servers
            .into_iter()
            .map(|(n, s)| Ok((n, s.description()?)))
            .collect::<Result<Vec<_>>>()?;
        let Some(name) = tui::pick(
            "MCP servers",
            "Enter lists tools · does not call a tool",
            rows,
            "",
        )
        .await?
        else {
            return Ok(());
        };
        name
    } else {
        tui::line!("{}", serde_json::to_string_pretty(&mcp::list()?)?);
        return Ok(());
    };
    let tool = args.next().map(str::to_owned);
    ensure!(args.next().is_none(), "usage: /mcp [server [tool]]");
    tui::work(true, async {
        tui::phase("Loading MCP tools");
        let result =
            mcp::tools(&server, tool.as_deref(), std::time::Duration::from_secs(30)).await?;
        if tool.is_none() && tui::active() {
            let tools = result["tools"]
                .as_array()
                .context("missing MCP tool list")?;
            tui::line!("  {} · {} tools", single(&server), tools.len());
            for t in tools {
                let desc = t["description"]
                    .as_str()
                    .unwrap_or_default()
                    .lines()
                    .next()
                    .unwrap_or_default();
                tui::line!(
                    "  {:<24}  {}",
                    single(t["name"].as_str().unwrap_or_default()),
                    fit(&single(desc), crate::style::size().0.saturating_sub(28))
                );
            }
        } else {
            tui::line!("{}", clean(&serde_json::to_string_pretty(&result)?));
        }
        Ok(())
    })
    .await
}

pub(crate) async fn copy(arg: &str, replies: &[String]) -> Result<()> {
    let (code, n) = if let Some(n) = arg.strip_prefix("code ") {
        (true, n)
    } else if arg == "code" {
        (true, "")
    } else {
        (false, arg)
    };
    let number = if n.is_empty() {
        1
    } else {
        n.trim()
            .parse::<usize>()
            .context("Use /copy, /copy N or /copy code N")?
    };
    let text = number
        .checked_sub(1)
        .and_then(|index| replies.iter().rev().nth(index))
        .with_context(|| match replies.len() {
            0 => "No reply to copy yet.".to_owned(),
            1 => "There is 1 reply to copy from.".into(),
            n => format!("There are {n} replies to copy from."),
        })?;
    let text = if code {
        let blocks = crate::markdown::blocks(text);
        let at = if blocks.len() > 1 && tui::active() {
            let rows = blocks
                .iter()
                .enumerate()
                .map(|(i, (lang, s))| {
                    (
                        (i + 1).to_string(),
                        format!(
                            "{lang} · {} lines · {}",
                            s.lines().count(),
                            single(s.lines().next().unwrap_or_default())
                        ),
                    )
                })
                .collect();
            let Some(n) = tui::pick(
                "Copy which code block?",
                &format!("Reply {number} from the end"),
                rows,
                "",
            )
            .await?
            else {
                return Ok(());
            };
            n.parse::<usize>()? - 1
        } else {
            0
        };
        blocks
            .into_iter()
            .nth(at)
            .context("no code block in this reply")?
            .1
    } else {
        text.clone()
    };
    tui::copy(clean(&text))?;
    tui::line!("  Copied · {} characters", text.chars().count());
    Ok(())
}

impl Console {
    pub(super) fn current_config(&self) -> Result<Config> {
        if let Some(agent) = &self.active {
            return Ok(agent.model.config.clone());
        }
        let mut cfg = self.overrides.load()?;
        if let Some(name) = &self.model {
            cfg.select(name)?;
        }
        if let Some(effort) = &self.effort {
            cfg.reasoning_effort = effort.clone();
        } else {
            cfg.override_effort(self.overrides.effort.as_deref())?;
        }
        Ok(cfg)
    }
    pub(super) async fn effort(&mut self, arg: &str) -> Result<()> {
        let mut cfg = self.current_config()?;
        if let Some(meta) = crate::model::catalog::cached(&cfg.endpoint)
            .and_then(|mut rows| rows.remove(&cfg.model))
        {
            cfg.metadata = meta;
        }
        let offered = cfg.efforts();
        let current = cfg.reasoning_effort.as_deref().unwrap_or("default");
        let choice;
        let arg = match arg {
            "" if tui::active() => {
                ensure!(
                    !offered.is_empty(),
                    "{} does not offer reasoning effort",
                    cfg.model
                );
                let rows = std::iter::once("default")
                    .chain(offered.iter().copied())
                    .map(|name| {
                        (
                            name.into(),
                            if name == current {
                                "current"
                            } else if name == "default" {
                                "use service default"
                            } else {
                                ""
                            }
                            .into(),
                        )
                    })
                    .collect();
                choice = tui::fixed_pick("Reasoning effort", &cfg.model, rows, current).await?;
                let Some(value) = choice.as_deref() else {
                    return Ok(());
                };
                value
            }
            "off" => "none",
            "on" if offered == ["none", "high"] => "high",
            _ => arg,
        };
        ensure!(
            arg == "default" || offered.contains(&arg),
            "{} takes /effort default or: {}",
            cfg.model,
            offered.join(", ")
        );
        let effort = (arg != "default").then(|| arg.to_owned());
        if tui::active() && !self.overrides.connection() {
            cfg.reasoning_effort = effort.clone();
            crate::config::save_effort(&cfg)?;
        }
        if let Some(agent) = &mut self.active {
            agent.model.config.reasoning_effort = effort.clone();
            agent.session.info.remember(&agent.model.config);
            agent.session.save_info()?;
        }
        self.effort = Some(effort);
        self.ui.notice(&format!("Effort: {arg}"));
        Ok(())
    }
    pub(super) async fn choose_model(&mut self, arg: &str) -> Result<()> {
        let mut cfg = self.current_config()?;
        let mut known = crate::model::catalog::available(&cfg.endpoint).unwrap_or_default();
        if let Some(service) = cfg.service.as_ref().filter(|c| !c.models.is_empty()) {
            known = service
                .models
                .iter()
                .map(|name| {
                    (
                        name.clone(),
                        crate::model::catalog::lookup(&cfg.endpoint, name),
                    )
                })
                .collect();
        }
        if !arg.is_empty() && arg != cfg.model && cfg.prefetch && tui::active() && known.is_empty()
        {
            let mut unavailable = false;
            tui::work(true, async {
                tui::phase("Checking model name");
                unavailable = crate::model::catalog(&cfg).await.is_err();
                Ok(())
            })
            .await?;
            if unavailable
                && !tui::confirm(format!(
                    "Model list unavailable · use {} anyway? [y/N]",
                    single(arg)
                ))
                .await?
            {
                return Ok(());
            }
            known = crate::model::catalog::available(&cfg.endpoint).unwrap_or_default();
        }
        let model = if arg.is_empty() {
            if known.is_empty() {
                tui::work(true, async {
                    tui::phase("Loading models");
                    crate::model::catalog(&cfg).await?;
                    Ok(())
                })
                .await?;
                known = crate::model::catalog::cached(&cfg.endpoint)
                    .context("model list unavailable")?;
            }
            if !tui::active() {
                for name in known.keys() {
                    tui::line!("  {name}");
                }
                return Ok(());
            }
            let rows = known
                .into_iter()
                .map(|(name, meta)| {
                    let mut desc = if name == cfg.model {
                        "current".to_string()
                    } else {
                        String::new()
                    };
                    if let Some(window) = meta.window {
                        desc += &format!(" {window} ctx");
                    }
                    (name, desc)
                })
                .collect();
            let Some(name) = tui::model_picker(rows, &cfg.model).await? else {
                return Ok(());
            };
            name
        } else if tui::active() && !known.is_empty() && !known.contains_key(arg) && arg != cfg.model
        {
            let mut names: Vec<_> = known.into_keys().collect();
            names.sort_by_cached_key(|n| tui::distance(arg, n));
            let mut rows = vec![(cfg.model.clone(), "keep current".to_string())];
            rows.extend(
                names
                    .into_iter()
                    .filter(|n| *n != cfg.model)
                    .take(3)
                    .map(|n| (n, "did you mean?".into())),
            );
            rows.push((arg.to_owned(), "use anyway".into()));
            let Some(name) = tui::pick("Model not listed", arg, rows, &cfg.model).await? else {
                return Ok(());
            };
            if name == cfg.model {
                return Ok(());
            }
            name
        } else {
            arg.to_owned()
        };
        let old = cfg.provider;
        let effort = cfg.reasoning_effort.clone();
        cfg.select(&model)?;
        if tui::active() && !self.overrides.connection() && self.overrides.effort.is_none() {
            crate::config::save_model(&cfg)?;
        }
        if cfg.provider != old {
            self.ui.notice(&format!(
                "Switched to {} · translating history without earlier reasoning",
                cfg.provider.name()
            ));
        }
        if cfg.reasoning_effort != effort {
            self.ui.notice(&format!(
                "Reasoning effort: {}",
                cfg.reasoning_effort.as_deref().unwrap_or("default")
            ));
        }
        self.effort = Some(cfg.reasoning_effort.clone());
        self.model = Some(model.clone());
        if let Some(agent) = &mut self.active {
            agent.switch_model(cfg);
            agent.session.info.remember(&agent.model.config);
            agent.session.save_info()?;
        } else {
            tui::reset_image_budget(Some(&model))?;
        }
        tui::refresh_footer();
        self.ui.notice(&format!("Model: {model}"));
        Ok(())
    }
}
