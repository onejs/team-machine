use crate::access::Edit;
use anyhow::Result;

#[derive(clap::Subcommand, Debug)]
pub enum Command {
    Invite {
        #[arg(required_unless_present = "device")]
        name: Option<String>,
        #[arg(long,conflicts_with_all=["name","bot","chat","level","expires"])]
        device: bool,
        #[arg(long, conflicts_with = "chat")]
        bot: Option<String>,
        #[arg(long)]
        chat: Option<String>,
        #[arg(long)]
        level: Option<String>,
        #[arg(long)]
        expires: Option<String>,
    },
    Join,
    /// Confirm the number shown on the other person's device
    Match {
        number: u8,
    },
    Grant {
        person: String,
        scope: String,
        level: String,
    },
    Revoke {
        person: String,
        scope: Option<String>,
    },
    Show {
        person: String,
        #[arg(long)]
        json: bool,
    },
    List {
        #[arg(long)]
        json: bool,
    },
}

pub fn run(cmd: Command) -> Result<i32> {
    let summary = matches!(
        cmd,
        Command::List { json: false } | Command::Show { json: false, .. }
    );
    let edit = match cmd {
        Command::Invite { device: true, .. } => Edit::Device,
        Command::Invite {
            name,
            bot,
            chat,
            level,
            expires,
            ..
        } => Edit::Invite {
            name: name.unwrap_or_default(),
            scope: bot
                .map(|id| format!("bot:{id}"))
                .or_else(|| chat.map(|id| format!("chat:{id}"))),
            level: level.unwrap_or_else(|| "read".into()),
            expires,
        },
        Command::Join => {
            let mut link = String::new();
            std::io::stdin().read_line(&mut link)?;
            Edit::Join { link }
        }
        // a wrong number spends the invitation, so a typo is caught here first
        Command::Match { number } => {
            let state: serde_json::Value = super::federated::DaemonClient::load()?
                .post_json("/api/access", &Edit::List { person: None })?;
            let waiting: Vec<_> = state["invites"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|invite| {
                    invite["choices"]
                        .as_array()
                        .is_some_and(|choices| choices.contains(&number.into()))
                })
                .filter_map(|invite| invite["id"].as_str())
                .collect();
            let [invite] = waiting[..] else {
                anyhow::bail!("no single device is waiting with that number")
            };
            Edit::Match {
                invite: invite.to_owned(),
                number,
            }
        }
        Command::Grant {
            person,
            scope,
            level,
        } => Edit::Grant {
            person,
            scope,
            level,
        },
        Command::Revoke { person, scope } => Edit::Revoke { person, scope },
        Command::List { .. } => Edit::List { person: None },
        Command::Show { person, .. } => Edit::List {
            person: Some(person),
        },
    };
    let value: serde_json::Value =
        super::federated::DaemonClient::load()?.post_json("/api/access", &edit)?;
    if let Some(link) = value["link"].as_str() {
        println!("{link}")
    } else if let Some(number) = value["number"].as_u64() {
        println!("Ask the owner to match {number} in People.")
    } else if value["approved"] == false {
        anyhow::bail!(
            "that is not the number on their device; the invite is cancelled, make a new one"
        )
    } else if value["approved"] == true {
        println!("Linked {}.", value["person"].as_str().unwrap_or_default())
    } else if summary {
        for person in value["people"].as_array().into_iter().flatten() {
            println!(
                "{}  {}",
                person["id"].as_str().unwrap_or_default(),
                person["name"].as_str().unwrap_or_default()
            );
        }
        for item in [&value, &value["shared"]] {
            for row in item["grants"].as_array().into_iter().flatten() {
                println!(
                    "{}  {}  {}  {}",
                    row["person"].as_str().unwrap_or("shared"),
                    row["scope"]
                        .as_str()
                        .or_else(|| row["target"].as_str())
                        .unwrap_or_default(),
                    row["level"].as_str().unwrap_or_default(),
                    row["title"].as_str().unwrap_or_default()
                );
            }
            for row in item["invites"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(item["devices"].as_array().into_iter().flatten())
            {
                println!(
                    "{}  {}",
                    row["id"].as_str().unwrap_or_default(),
                    row["person"]
                        .as_str()
                        .or_else(|| row["name"].as_str())
                        .unwrap_or_default()
                );
            }
        }
    } else {
        println!("{}", serde_json::to_string_pretty(&value)?)
    }
    Ok(0)
}
