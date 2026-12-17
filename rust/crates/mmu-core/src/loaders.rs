//! Последняя версия загрузчика для версии игры (перенос `mod_updater_logic.get_latest_loader_version`):
//! Fabric и Quilt — их meta API, Forge — promotions_slim.json, NeoForge — maven-metadata.xml.

use anyhow::{Context, Result};
use serde_json::Value;

pub const FABRIC_META: &str = "https://meta.fabricmc.net/v2";
pub const QUILT_META: &str = "https://meta.quiltmc.org/v3";
const FORGE_PROMOS: &str = "https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json";
const NEOFORGE_MAVEN: &str = "https://maven.neoforged.net/releases/net/neoforged/neoforge/maven-metadata.xml";

/// Числа версии: «1.21.1» → [1, 21, 1]; None — не версия (снапшот вида 24w14a).
fn release(version: &str) -> Option<Vec<u64>> {
    let core = version.split(['-', '+']).next()?;
    core.split('.').map(|p| p.parse().ok()).collect()
}

fn is_prerelease(version: &str) -> bool {
    let lower = version.to_lowercase();
    ["alpha", "beta", "rc", "pre", "snapshot"].iter().any(|w| lower.contains(w))
}

/// Самая новая версия игры из справочника, не новее версии пользователя.
fn best_game_version(all: &[Value], game_version: &str) -> Option<String> {
    let user = release(game_version)?;
    all.iter()
        .filter_map(|v| v["version"].as_str())
        .filter_map(|v| release(v).map(|r| (r, v)))
        .filter(|(r, _)| *r <= user)
        .max_by(|a, b| a.0.cmp(&b.0).then_with(|| is_prerelease(b.1).cmp(&is_prerelease(a.1))))
        .map(|(_, v)| v.to_string())
}

fn meta_loader_version(agent: &ureq::Agent, base: &str, game_version: &str) -> Result<Option<String>> {
    let games: Vec<Value> = agent.get(&format!("{base}/versions/game")).call()?.into_json()?;
    let Some(best) = best_game_version(&games, game_version) else { return Ok(None) };
    let loaders: Vec<Value> = agent.get(&format!("{base}/versions/loader/{best}")).call()?.into_json()?;
    let stable = |info: &Value| match info.get("stable") {
        Some(flag) => flag == true,
        None => info["version"].as_str().is_some_and(|v| !is_prerelease(v)),
    };
    let pick = loaders.iter().find(|v| stable(&v["loader"])).or(loaders.first());
    Ok(pick.and_then(|v| v["loader"]["version"].as_str()).map(str::to_string))
}

/// Префикс версии NeoForge: 1.20.4 → «20.4.», 1.21 → «21.0.», 26.3 → «26.3.0.» (точка в конце обязательна).
pub fn neoforge_prefix(game_version: &str) -> Option<String> {
    let parts: Vec<&str> = game_version.split('.').collect();
    if parts.len() < 2 || !parts.iter().take(3).all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())) {
        return None;
    }
    let third = parts.get(2).copied().unwrap_or("0");
    Some(if parts[0] == "1" { format!("{}.{third}.", parts[1]) } else { format!("{}.{}.{third}.", parts[0], parts[1]) })
}

pub fn pick_neoforge(all: &[String], game_version: &str) -> Option<String> {
    let prefix = neoforge_prefix(game_version)?;
    let mut candidates: Vec<(Vec<u64>, &String)> = all
        .iter()
        .filter(|v| v.starts_with(&prefix))
        .filter_map(|v| release(v).map(|r| (r, v)))
        .collect();
    candidates.sort();
    candidates.reverse();
    candidates.iter().find(|(_, v)| !is_prerelease(v)).or(candidates.first()).map(|(_, v)| (*v).clone())
}

/// Последняя стабильная версия загрузчика для версии игры. Ok(None) — такой нет.
pub fn latest_loader_version(agent: &ureq::Agent, loader: &str, game_version: &str) -> Result<Option<String>> {
    match loader {
        "fabric" => meta_loader_version(agent, FABRIC_META, game_version),
        "quilt" => meta_loader_version(agent, QUILT_META, game_version),
        "forge" => {
            let data: Value = agent.get(FORGE_PROMOS).call().context("Forge")?.into_json()?;
            Ok(data["promos"][format!("{game_version}-latest")].as_str().map(str::to_string))
        }
        "neoforge" => {
            let xml = agent.get(NEOFORGE_MAVEN).call().context("NeoForge")?.into_string()?;
            let versions: Vec<String> = xml
                .split("<version>")
                .skip(1)
                .filter_map(|part| part.split("</version>").next())
                .map(|v| v.trim().to_string())
                .collect();
            Ok(pick_neoforge(&versions, game_version))
        }
        _ => Ok(None),
    }
}

/// Скачивает файл целиком (установщики, серверные jar): через `.part`, чтобы не оставить обрывок.
pub fn download(agent: &ureq::Agent, url: &str, dest: &std::path::Path) -> Result<()> {
    let response = agent.get(url).call().with_context(|| format!("не скачался {url}"))?;
    let part = dest.with_extension(format!(
        "{}part",
        dest.extension().map(|e| format!("{}.", e.to_string_lossy())).unwrap_or_default()
    ));
    let mut file = std::fs::File::create(&part)?;
    std::io::copy(&mut response.into_reader(), &mut file)?;
    drop(file);
    std::fs::rename(&part, dest)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn neoforge() {
        assert_eq!(neoforge_prefix("1.20.4").as_deref(), Some("20.4."));
        assert_eq!(neoforge_prefix("1.21").as_deref(), Some("21.0."));
        assert_eq!(neoforge_prefix("26.3").as_deref(), Some("26.3.0."));
        let all: Vec<String> = ["21.1.9", "21.1.77", "21.10.1", "21.1.80-beta"].iter().map(|s| s.to_string()).collect();
        assert_eq!(pick_neoforge(&all, "1.21.1").as_deref(), Some("21.1.77"));
    }

    #[test]
    fn best_game() {
        let all = vec![json!({"version": "1.21.4"}), json!({"version": "1.21.1"}), json!({"version": "24w14a"}), json!({"version": "1.20.1"})];
        assert_eq!(best_game_version(&all, "1.21.1").as_deref(), Some("1.21.1"));
        assert_eq!(best_game_version(&all, "1.21.2").as_deref(), Some("1.21.1"));
    }
}
