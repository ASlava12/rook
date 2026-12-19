use anyhow::{Result, ensure};
use rook_core::remote_agents::discovery::Mode;

pub(crate) fn run(probe: bool, lookup: bool, json: bool) -> Result<()> {
    // Bootstrap policy belongs to the operator, never the current repository.
    let settings = rook_core::Config::load()?.remote_agents.discovery;
    let targets = settings.targets().map_err(|error| anyhow::anyhow!("remote_agents.discovery: {error}"))?;
    let results = if probe || lookup {
        ensure!(
            settings.mode != Mode::Off,
            "Discovery is off. Configure remote_agents.discovery.mode in the operator config first."
        );
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        if lookup {
            let stats = runtime.block_on(settings.lookup());
            runtime.shutdown_background();
            let stats = stats.map_err(anyhow::Error::msg)?;
            if json {
                println!("{}", serde_json::json!({"mode":settings.mode,"bootstrap":targets,"lookup":stats}));
            } else {
                println!(
                    "Mainline lookup · {} queried · {} replies · {} from referrals · {} filtered",
                    stats.queried, stats.replies, stats.referral_replies, stats.filtered
                );
            }
            ensure!(stats.replies > 0, "No valid find_node replies");
            return Ok(());
        }
        let results = runtime.block_on(settings.probe());
        runtime.shutdown_background();
        Some(results.map_err(anyhow::Error::msg)?)
    } else {
        None
    };
    if json {
        println!(
            "{}",
            serde_json::json!({"mode":settings.mode, "bootstrap":targets,"allowed_peers":settings.allowed_peers, "probes":results})
        );
    } else {
        println!("Mainline bootstrap mode {:?}", settings.mode);
        if let Some(results) = &results {
            for result in results {
                println!("{}  {}", result.target, result.status);
            }
            println!("A ping confirms reachability only. It grants no access to Rook.");
        } else {
            for target in targets {
                println!("  {target}");
            }
            for peer in &settings.allowed_peers {
                println!("  allowed referral {peer}");
            }
            println!("Offline preview. Use --probe for UDP pings or --lookup for a routing check.");
        }
    }
    if let Some(results) = results {
        ensure!(
            results.iter().any(|r| r.status == "reply"),
            "No bootstrap node returned a valid ping response"
        );
    }
    Ok(())
}
