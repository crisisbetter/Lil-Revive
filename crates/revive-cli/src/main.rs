//! Command line front end. It uses the same engine, consent questions and
//! approvals as the desktop app; answers are typed (or piped) as numbers.

use anyhow::{bail, Result};
use revive_core::{app::App, ctx::*, model::Outcome};
use std::{io::Write, sync::Arc};

const HELP: &str = "REVIVE command line

  revive-cli games                    list installed games
  revive-cli troubleshoot <problem>   diagnose; changes nothing
  revive-cli fix <problem>            diagnose, repair and test
  revive-cli sessions                 list repair sessions
  revive-cli undo <session>           put back everything a session changed
  revive-cli report <case>            print the report of a case
  revive-cli cases                    list earlier cases

<problem> is a game name, optionally with what goes wrong, or a game folder:
  revive-cli troubleshoot \"sims 3 crashes on startup\"

Options: --details  show paths and reasons   --init-secs N  start time that counts as healthy";

struct Console {
    details: bool,
}
impl Ui for Console {
    fn emit(&self, e: ConsoleEvent) {
        println!("{}  {:<10} {}", e.at.with_timezone(&chrono::Local).format("%H:%M:%S"), format!("{:?}", e.kind).to_lowercase(), e.text);
        if let (true, Some(d)) = (self.details, e.detail) {
            d.lines().for_each(|l| println!("{:21}{l}", ""));
        }
    }
    fn ask(&self, q: Question, cancel: &Cancel) -> Option<usize> {
        println!("\n? {}", q.text);
        q.detail.iter().flat_map(|d| d.lines()).for_each(|l| println!("  {l}"));
        q.options.iter().enumerate().for_each(|(i, o)| println!("  {}) {o}", i + 1));
        loop {
            print!("  Choose 1-{}: ", q.options.len());
            let _ = std::io::stdout().flush();
            let mut s = String::new();
            // End of input means nobody is there to agree.
            if std::io::stdin().read_line(&mut s).unwrap_or(0) == 0 {
                cancel.cancel();
                println!();
                return None;
            }
            match s.trim().parse::<usize>() {
                Ok(n) if (1..=q.options.len()).contains(&n) => {
                    println!();
                    return Some(n - 1);
                }
                _ => println!("  Please type one of the numbers."),
            }
        }
    }
}

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("{e:#}");
            std::process::exit(2);
        }
    }
}

fn run() -> Result<i32> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let details = args.iter().position(|a| a == "--details").map(|i| args.remove(i)).is_some();
    let mut secs = None;
    if let Some(i) = args.iter().position(|a| a == "--init-secs") {
        args.remove(i);
        if i >= args.len() {
            bail!("--init-secs needs a number");
        }
        secs = Some(args.remove(i).parse::<u64>()?.clamp(1, 900));
    }
    let cmd = if args.is_empty() { "help".into() } else { args.remove(0) };
    let rest = args.join(" ");
    let need = |what: &str| if rest.trim().is_empty() { bail!("{cmd} needs {what}\n\n{HELP}") } else { Ok(()) };
    if matches!(cmd.as_str(), "help" | "--help" | "-h") {
        println!("{HELP}");
        return Ok(0);
    }
    let app = App::open()?;
    let mut e = app.engine(Arc::new(Console { details }), Cancel::default());
    e.init_secs = secs.or(e.init_secs);
    match cmd.as_str() {
        "games" => {
            for g in e.discover()? {
                println!("{:<40} {:<12} {}", g.name, format!("{:?}", g.store), g.install_dir.display());
            }
        }
        "troubleshoot" => {
            need("a game name")?;
            app.troubleshoot(&e, &rest)?;
        }
        "fix" => {
            need("a game name")?;
            let c = app.fix(&e, &rest)?;
            return Ok(i32::from(!matches!(c.outcome, Some(Outcome::Resolved | Outcome::NothingWrongFound))));
        }
        "sessions" => app.sessions().iter().for_each(|s| println!("{}  {}  {:?}  {}", s.id, s.started.format("%Y-%m-%d %H:%M"), s.status, s.game)),
        "cases" => app.db.cases()?.iter().for_each(|c| println!("{}  {}  {}  {}", c.id, &c.created[..16.min(c.created.len())], c.outcome.as_deref().unwrap_or("diagnosed"), c.game)),
        "undo" => {
            need("a session id")?;
            e.undo(rest.trim())?;
        }
        "report" => {
            need("a case id")?;
            println!("{}", app.report(rest.trim())?.ok_or_else(|| anyhow::anyhow!("no such case"))?);
        }
        _ => bail!("unknown command {cmd}\n\n{HELP}"),
    }
    Ok(0)
}
