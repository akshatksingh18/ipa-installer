//! How the install flow talks to a person: in a terminal here, in the window in `worker.rs`.

use std::io::Write;
use std::sync::Arc;

use anyhow::{Result, bail};
use dialoguer::{Confirm, Input, Password, Select};
use plume_core::auth::{TwoFactorAction, TwoFactorMethod, TwoFactorRequest};
use serde::Serialize;

pub type SharedHost = Arc<dyn Host + Send + Sync>;

#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    Phone,
    Apple,
    Sign,
    Send,
    Confirm,
}

/// What is about to happen, shown before anything reaches the iPhone.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Review {
    /// The iPhone it goes on, when several are known.
    pub iphone: Option<String>,
    pub name: String,
    pub new: String,
    /// The version on the iPhone now, for an update.
    pub now: Option<String>,
    pub warnings: Vec<String>,
}

/// An iPhone that an app can go on.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Place {
    pub name: String,
    pub text: String,
    pub button: &'static str,
}

pub trait Host {
    fn say(&self, line: &str);
    fn step(&self, step: Step);
    fn percent(&self, percent: i32);
    fn review(&self, review: &Review) -> Result<bool>;
    fn confirm(&self, question: &str, default: bool) -> Result<bool>;
    fn choose(&self, question: &str, items: &[String]) -> Result<usize>;
    /// Asks where an app goes, or which iPhone is meant when there is no app.
    fn place(&self, app: Option<&str>, places: &[Place]) -> Result<usize> {
        let question = match app {
            Some(app) => format!("Where should {app} go?"),
            None => "Which iPhone?".into(),
        };
        let items: Vec<String> = places
            .iter()
            .map(|place| format!("{}: {}", place.name, place.text))
            .collect();
        self.choose(&question, &items)
    }
    fn credentials(&self) -> Result<(String, String)>;
    fn code(&self, request: &TwoFactorRequest) -> Result<TwoFactorAction>;
}

pub struct Terminal;

impl Host for Terminal {
    fn say(&self, line: &str) {
        println!("  {line}");
    }

    fn step(&self, step: Step) {
        let title = match step {
            Step::Phone => "iPhone",
            Step::Apple => "Apple ID",
            Step::Sign => "Sign",
            Step::Send => "Install (keep the iPhone unlocked)",
            Step::Confirm => "Check",
        };
        println!("\n{title}");
    }

    fn percent(&self, percent: i32) {
        print!("\r  {percent}%  ");
        if percent >= 100 {
            println!();
        }
        std::io::stdout().flush().ok();
    }

    fn review(&self, review: &Review) -> Result<bool> {
        println!("\nPlan");
        if let Some(iphone) = &review.iphone {
            println!("  On {iphone}:");
        }
        match &review.now {
            Some(now) => println!(
                "  Update {} from {now} to {}. iOS keeps its data on an update.",
                review.name, review.new
            ),
            None => println!("  Install {} {} as a new app.", review.name, review.new),
        }
        for warning in &review.warnings {
            println!("  WARNING: {warning}");
        }
        self.confirm("Continue?", review.warnings.is_empty())
    }

    fn confirm(&self, question: &str, default: bool) -> Result<bool> {
        Ok(Confirm::new()
            .with_prompt(format!("  {question}"))
            .default(default)
            .interact()?)
    }

    fn choose(&self, question: &str, items: &[String]) -> Result<usize> {
        Ok(Select::new()
            .with_prompt(format!("  {question}"))
            .items(items)
            .default(0)
            .interact()?)
    }

    fn credentials(&self) -> Result<(String, String)> {
        let email: String = Input::new()
            .with_prompt("  Apple ID email")
            .interact_text()?;
        let password = Password::new()
            .with_prompt("  Password (hidden while you type)")
            .interact()?;
        Ok((email.trim().to_string(), password))
    }

    fn code(&self, request: &TwoFactorRequest) -> Result<TwoFactorAction> {
        let phones = &request.trusted_phone_numbers;
        let prompt = match request.method {
            TwoFactorMethod::Sms => "  Code from the text message",
            TwoFactorMethod::Device if phones.is_empty() => "  Code shown on your Apple device",
            TwoFactorMethod::Device => {
                "  Code shown on your Apple device (or type sms for a text message)"
            }
        };
        let answer: String = Input::new().with_prompt(prompt).interact_text()?;
        let answer = answer.trim();
        if !answer.eq_ignore_ascii_case("sms") || phones.is_empty() {
            return Ok(TwoFactorAction::SubmitCode(answer.to_string()));
        }
        let labels: Vec<String> = phones
            .iter()
            .map(|p| format!("Number ending in {}", p.last_two_digits))
            .collect();
        let choice = self.choose("Send it to", &labels)?;
        Ok(TwoFactorAction::SendSms(phones[choice].id))
    }
}

/// Passes progress on and refuses every question, for work nobody is watching.
pub struct Unattended(pub SharedHost);

impl Host for Unattended {
    fn say(&self, line: &str) {
        self.0.say(line);
    }

    fn step(&self, step: Step) {
        self.0.step(step);
    }

    fn percent(&self, percent: i32) {
        self.0.percent(percent);
    }

    /// The install flow has already refused anything but a safe update.
    fn review(&self, review: &Review) -> Result<bool> {
        if let Some(warning) = review.warnings.first() {
            bail!("Stopped before changing anything: {warning}");
        }
        Ok(true)
    }

    fn confirm(&self, question: &str, _: bool) -> Result<bool> {
        bail!("Stopped, because this needs you to decide: {question}")
    }

    fn choose(&self, question: &str, _: &[String]) -> Result<usize> {
        bail!("Stopped, because this needs you to decide: {question}")
    }

    fn credentials(&self) -> Result<(String, String)> {
        bail!("Sign in to Apple first")
    }

    fn code(&self, _: &TwoFactorRequest) -> Result<TwoFactorAction> {
        bail!("Sign in to Apple first")
    }
}
