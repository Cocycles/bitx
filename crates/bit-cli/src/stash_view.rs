//! `bitx revert` and `bitx stash save | load | list`.

use std::time::Instant;

use anyhow::Result;
use bit_core::checkout::{CheckoutReport, Strategy};
use bit_core::remote::Remote;
use bit_core::workspace::Workspace;

use crate::pretty::Style;

/// The components a revert or stash load wrote: their files, merges and conflicts.
fn print_written(st: &Style, r: &CheckoutReport) {
    for c in &r.checked {
        let mut detail = vec![format!("{} written", c.written)];
        if c.removed > 0 {
            detail.push(format!("{} removed", c.removed));
        }
        if !c.merged.is_empty() {
            detail.push(format!("{} merged", c.merged.len()));
        }
        if !c.conflicts.is_empty() {
            detail.push(format!(
                "{} conflict{}",
                c.conflicts.len(),
                if c.conflicts.len() == 1 { "" } else { "s" }
            ));
        }
        let mark = if c.conflicts.is_empty() {
            st.magenta("↺")
        } else {
            st.yellow("!")
        };
        println!("   {mark} {}  {}", c.id, st.dim(&detail.join(" · ")));
        for f in &c.conflicts {
            println!("       {} {f}", st.yellow("conflict"));
        }
    }
    for (id, why) in &r.skipped {
        println!("   {} {}  {}", st.dim("·"), id, st.dim(why));
    }
}

pub fn revert(pattern: &str, to: &str, skip_install: bool) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    let started = Instant::now();
    let r = bit_core::revert::revert(&ws, &Remote::new(), pattern, to)?;
    let n = r.checked.len();
    if n == 0 {
        println!(
            " {} {}  {}",
            st.green("✓"),
            st.bold("nothing to revert"),
            st.dim(&format!(
                "{} already have {to}'s files · {} ms",
                r.up_to_date,
                started.elapsed().as_millis()
            ))
        );
    } else {
        println!(
            " {} {}  {}",
            st.green("✓"),
            st.bold(&format!(
                "reverted {n} component{} to {to}'s files",
                if n == 1 { "" } else { "s" }
            )),
            st.dim(&format!(
                "their versions unchanged · {} ms",
                started.elapsed().as_millis()
            ))
        );
    }
    print_written(&st, &r);
    if n > 0 && !skip_install {
        println!();
        crate::remote_cmds::install(false, false, false, false, false, false)?;
    }
    Ok(())
}

pub fn save(pattern: Option<&str>, message: Option<&str>, include_new: bool) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    let ids = bit_core::stash::save(&ws, &Remote::new(), pattern, message, include_new)?;
    if ids.is_empty() {
        println!(" {} {}", st.dim("·"), "no modified components to stash");
        return Ok(());
    }
    println!(
        " {} {}  {}",
        st.green("✓"),
        st.bold(&format!(
            "stashed {} component{}",
            ids.len(),
            if ids.len() == 1 { "" } else { "s" }
        )),
        st.dim("their files are back at their versions")
    );
    for id in &ids {
        println!("   {} {id}", st.dim("·"));
    }
    println!(
        "   {}",
        st.dim(bit_core::cmds!("{BIT} stash load brings them back"))
    );
    Ok(())
}

pub fn load(stash_id: Option<&str>, strategy: Strategy) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    let r = bit_core::stash::load(&ws, &Remote::new(), stash_id, strategy)?;
    let n = r.checked.len();
    println!(
        " {} {}",
        st.green("✓"),
        st.bold(&format!(
            "loaded the stash: {n} component{}",
            if n == 1 { "" } else { "s" }
        ))
    );
    print_written(&st, &r);
    Ok(())
}

pub fn list() -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    let stashes = bit_core::stash::list(&ws)?;
    if stashes.is_empty() {
        println!(" {} {}", st.dim("·"), "no stashes");
        return Ok(());
    }
    for s in stashes.iter().rev() {
        let n = s.components.len();
        println!(
            " {}  {}  {}",
            st.bold(&s.id),
            s.message.as_deref().unwrap_or(""),
            st.dim(&format!("{n} component{}", if n == 1 { "" } else { "s" }))
        );
        for id in &s.components {
            println!("   {} {id}", st.dim("·"));
        }
    }
    Ok(())
}
