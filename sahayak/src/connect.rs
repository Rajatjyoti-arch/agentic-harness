//! `sahayak connect`: links an API key and picks a model. Nothing is saved before the key has worked.

use crate::cloud::{self, Offer, PROVIDERS, Provider};
use crate::config::{self, Config};
use crate::llm::Endpoint;
use crate::ui::Ui;
use std::path::Path;

/// As many as fit on a screen.
const SHOWN: usize = 15;

pub async fn connect(ui: &Ui, home: &Path, who: &str, model: &str) -> Result<Endpoint, String> {
    let who = if who.is_empty() { choose_provider(ui).await? } else { who.to_string() };
    let ep = if who == "local" {
        config::detect().await?
    } else {
        let p = cloud::named(&who).ok_or_else(|| {
            let names: Vec<&str> = PROVIDERS.iter().map(|p| p.name).collect();
            format!("there is no provider \"{who}\". Use {}, local, or the address of a server", names.join(", "))
        })?;
        let old = cloud::key(p.key);
        let offers = match &old {
            Some(key) => Some(cloud::models(&p, key).await),
            None => None,
        };
        let (offers, typed) = match offers {
            Some(Ok(offers)) => (offers, None),
            Some(Err(e)) if std::env::var(p.key).is_ok_and(|k| !k.trim().is_empty()) => {
                return Err(format!("{e}\nThe key is from {} in your environment. Change it there", p.key));
            }
            failed => {
                if let Some(Err(e)) = failed {
                    ui.warn(&format!("The saved key: {e}"));
                }
                let key = ui.secret(&format!("API key for {} (hidden) › ", p.name)).await.ok_or("no key was given")?;
                (cloud::models(&p, &key).await?, Some(key))
            }
        };
        let offer = choose_model(ui, &p, &offers, model).await?;
        if let Some(key) = typed {
            cloud::save_key(p.key, &key)?;
            ui.quiet("the key is saved where only you can read it");
        }
        p.endpoint(&offer)
    };
    let mut cfg = Config::load(home)?;
    cfg.model = Some(ep.clone());
    cfg.save(home)?;
    ui.line(&format!("Connected: {} at {}", ep.model, ep.url));
    Ok(ep)
}

async fn choose_provider(ui: &Ui) -> Result<String, String> {
    ui.line("Which AI should do the work?");
    for (i, p) in PROVIDERS.iter().enumerate() {
        let note = if cloud::key(p.key).is_some() { ", key found" } else { "" };
        ui.line(&format!("{:>3}  {:<11}{}{note}", i + 1, p.name, p.makes));
    }
    ui.line(&format!("{:>3}  local      a model on this computer", PROVIDERS.len() + 1));
    let said = ui.word("number, name or address of another server › ").await.ok_or("say which: sahayak connect NAME")?;
    Ok(match said.parse::<usize>() {
        Ok(n) if n == PROVIDERS.len() + 1 => "local".into(),
        Ok(n) => PROVIDERS.get(n.wrapping_sub(1)).map_or(said, |p| p.name.into()),
        Err(_) => said,
    })
}

/// The offers that a few letters may mean. The whole name means only that one.
fn meant<'a>(offers: &'a [Offer], said: &str) -> Vec<&'a Offer> {
    let low = said.to_lowercase();
    match offers.iter().find(|o| o.id.to_lowercase() == low) {
        Some(o) => vec![o],
        None => offers.iter().filter(|o| low.split_whitespace().all(|w| o.id.to_lowercase().contains(w))).collect(),
    }
}

async fn choose_model(ui: &Ui, p: &Provider, offers: &[Offer], said: &str) -> Result<Offer, String> {
    if offers.is_empty() {
        return Err(format!("{} has no models for this key", p.name));
    }
    let mut said = said.to_string();
    loop {
        let found = meant(offers, &said);
        if let ([one], false) = (&found[..], said.is_empty()) {
            return Ok((*one).clone());
        }
        let shown = if found.is_empty() { offers.iter().collect() } else { found };
        if !said.is_empty() {
            let n = if meant(offers, &said).is_empty() { "No model is".into() } else { format!("{} models are", shown.len()) };
            ui.line(&format!("{n} named like \"{said}\"."));
        }
        for (i, o) in shown.iter().take(SHOWN).enumerate() {
            ui.line(&format!("{:>3}  {}", i + 1, o.id));
        }
        if shown.len() > SHOWN {
            ui.line(&format!("     and {} more", shown.len() - SHOWN));
        }
        let hint = format!("say which: sahayak connect {} MODEL", p.name);
        let next = ui.word("number, or part of a name › ").await.ok_or(hint)?;
        match next.parse::<usize>().ok().and_then(|n| shown.get(n.wrapping_sub(1))) {
            Some(o) => return Ok((*o).clone()),
            None => said = next,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_model_by_part_of_its_name() {
        let offers: Vec<Offer> =
            ["big-4", "big-4-mini", "small-2"].iter().map(|id| Offer { id: id.to_string(), ctx: 1 }).collect();
        let ids = |said: &str| meant(&offers, said).iter().map(|o| o.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids("Big-4"), ["big-4"]);
        assert_eq!(ids("big"), ["big-4", "big-4-mini"]);
        assert_eq!(ids("mini 4"), ["big-4-mini"]);
        assert!(ids("other").is_empty());
    }
}
