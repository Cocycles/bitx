//! The workspace's TypeScript judging a type change by where the type is used: a member removed from an exported
//! object type is breaking even though the old and new types are assignable both ways (code reading it, and object
//! literals setting it, no longer compile), and the exports whose types name a changed declaration - their text the
//! same - are compared too: a function's parameters as inputs, its return as an output, a type alias both ways.

use crate::common;

use common::Helper;
use std::path::{Path, PathBuf};

/// A package in a Bit runtime's pnpm store (`@types/react`), as Bit's runtime installs it: under `$HOME/.bitx/runtime`,
/// else the user's own `~/.bitx/runtime` (the tests may run with another `HOME`). None when there's none - the case
/// is skipped ([`common::skipped_without_typescript`]).
fn runtime_package(store_prefix: &str, path: &[&str], marker: &str) -> Option<PathBuf> {
    let own = std::process::Command::new("sh")
        .arg("-c")
        .arg("eval echo ~$(id -un)")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|h| !h.is_empty());
    for home in std::env::var("HOME").ok().into_iter().chain(own) {
        let runtime = PathBuf::from(home).join(".bitx").join("runtime");
        for r in std::fs::read_dir(runtime).into_iter().flatten().flatten() {
            let pnpm = r.path().join("node_modules").join(".pnpm");
            for e in std::fs::read_dir(&pnpm).into_iter().flatten().flatten() {
                let pkg = path
                    .iter()
                    .fold(e.path().join("node_modules"), |p, s| p.join(s));
                if e.file_name().to_string_lossy().starts_with(store_prefix)
                    && pkg.join(marker).is_file()
                {
                    return Some(pkg);
                }
            }
        }
    }
    None
}

fn link(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
    common::symlink(src, dst).unwrap();
}

/// A workspace with TypeScript (and, with `react`, React's types) in its node_modules and `ui/<name>` tagged with
/// `src` as its `index.ts`.
fn workspace(name: &str, src: &str, react: bool) -> Option<Helper> {
    let Some(ts) = common::typescript_package() else {
        common::skipped_without_typescript(module_path!());
        return None;
    };
    let types = if react {
        match runtime_package("@types+react@", &["@types", "react"], "index.d.ts") {
            Some(t) => Some(t),
            None => {
                common::skipped_without_typescript(&format!(
                    "{} (no @types/react)",
                    module_path!()
                ));
                return None;
            }
        }
    } else {
        None
    };
    let h = Helper::new();
    link(&ts, &h.ws.join("node_modules").join("typescript"));
    if let Some(types) = types {
        link(
            &types,
            &h.ws.join("node_modules").join("@types").join("react"),
        );
        h.write(
            "node_modules/react/package.json",
            r#"{ "name": "react", "version": "19.0.0", "types": "../@types/react/index.d.ts" }"#,
        );
    }
    h.write(&format!("ui/{name}/index.ts"), src);
    h.bit(&format!("add ui/{name}"));
    h.bit("tag -m first");
    Some(h)
}

/// Each change's name and verdict in `api --diff --json`.
fn verdicts(h: &Helper) -> (Vec<(String, String, String)>, String) {
    let v = h.json("api --diff");
    let changes = v
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["changes"].as_array().cloned().unwrap_or_default())
        .map(|c| {
            (
                c["name"].as_str().unwrap_or_default().to_string(),
                c["verdict"].as_str().unwrap_or_default().to_string(),
                c["reason"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    (changes, v.to_string())
}

fn verdict_of(changes: &[(String, String, String)], name: &str) -> String {
    changes
        .iter()
        .find(|(n, _, _)| n == name)
        .map(|(_, v, _)| v.clone())
        .unwrap_or_else(|| "absent".into())
}

const BUTTON_BEFORE: &str = r#"import type { ReactNode, ButtonHTMLAttributes } from 'react';

export const ButtonSizes = { X_SMALL: 'xSmall', SMALL: 'small', DEFAULT: 'default', LARGE: 'large' } as const;
export type ButtonSizeType = (typeof ButtonSizes)[keyof typeof ButtonSizes];
export type IconNameType = 'add' | 'close' | 'search';

export type BaseButtonProps = ButtonHTMLAttributes<HTMLButtonElement> & {
  children?: ReactNode;
  className?: string;
  variant?: 'primary' | 'secondary';
  tooltip?: { content: string };
};

export type ButtonPropsWithIcons = BaseButtonProps & {
  size?: Exclude<ButtonSizeType, 'xSmall'>;
  icon?: IconNameType;
  suffixIcon?: IconNameType;
  iconNode?: ReactNode;
  suffixIconNode?: ReactNode;
  loading?: boolean;
};

export type ButtonPropsWithoutIcon = BaseButtonProps & {
  size?: 'xSmall';
  icon?: never;
  suffixIcon?: never;
  iconNode?: never;
  suffixIconNode?: never;
  loading?: never;
};

export type ButtonProps = ButtonPropsWithIcons | ButtonPropsWithoutIcon;

export const Button = ({ icon, suffixIcon, size, loading, ...props }: ButtonProps) => props.children;
"#;

/// The six members of the icon-less variant commented out: `ButtonPropsWithoutIcon` and `BaseButtonProps` & {} are
/// assignable both ways, yet `<Button size="xSmall">` and `(p: ButtonPropsWithoutIcon) => p.size` stop compiling.
fn button_after() -> String {
    let start = BUTTON_BEFORE
        .find("export type ButtonPropsWithoutIcon")
        .unwrap();
    let end = BUTTON_BEFORE[start..].find("};").unwrap() + start;
    let body: String = BUTTON_BEFORE[start..end]
        .lines()
        .map(|l| {
            if l.trim_start().starts_with("export") {
                l.to_string()
            } else {
                format!("  // {}", l.trim())
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "{}{}\n{}",
        &BUTTON_BEFORE[..start],
        body,
        &BUTTON_BEFORE[end..]
    )
}

/// A Button component whose icon-less props variant loses its members: breaking in `api --diff`, `status` and
/// `impact`, with `ButtonProps` and `Button` named - their text is the same, their types aren't.
#[test]
fn a_props_variant_losing_its_members_is_breaking_through_the_types_that_name_it() {
    let Some(h) = workspace("button", BUTTON_BEFORE, true) else {
        return;
    };
    h.write("ui/button/index.ts", &button_after());
    let (changes, text) = verdicts(&h);
    assert_eq!(
        verdict_of(&changes, "ButtonPropsWithoutIcon"),
        "breaking",
        "{text}"
    );
    assert_eq!(verdict_of(&changes, "ButtonProps"), "breaking", "{text}");
    assert_eq!(verdict_of(&changes, "Button"), "breaking", "{text}");
    assert!(!text.contains("equivalent type"), "{text}");
    // the reasons name the member and the declaration the dependents lead back to
    let reason = |n: &str| {
        changes
            .iter()
            .find(|(x, _, _)| x == n)
            .map(|(_, _, r)| r.clone())
            .unwrap_or_default()
    };
    assert!(
        reason("ButtonPropsWithoutIcon").contains("`size` removed"),
        "{text}"
    );
    assert!(
        reason("ButtonProps").contains("through `ButtonPropsWithoutIcon`"),
        "{text}"
    );
    assert!(reason("Button").contains("xSmall"), "{text}");
    let diff = h.bit("api --diff");
    assert!(diff.contains("breaking · major"), "{diff}");
    h.judge_status_api();
    let status = h.bit("status");
    assert!(status.contains("⚠ breaking"), "{status}");
    let json = h.json("status").to_string();
    assert!(
        json.contains("\"bump\":\"major\"")
            && json.contains("ButtonProps")
            && json.contains("through `ButtonPropsWithoutIcon`"),
        "{json}"
    );
    let impact = common::strip_ansi(&h.bit("impact --offline"));
    assert!(impact.contains("breaking"), "{impact}");
    let impact_json = h.json("impact --offline").to_string();
    assert!(
        impact_json.contains("\"ButtonProps\"") && impact_json.contains("\"Button\""),
        "{impact_json}"
    );
}

/// Members compared by name and position: an optional property removed from an interface breaks, one added doesn't.
#[test]
fn optional_properties_removed_break_and_added_ones_do_not() {
    let Some(h) = workspace("opts", "export interface Options { mode?: string; debug?: boolean }\nexport type Settings = { a: string } & { retries?: number; label?: string };\n", false) else {
        return;
    };
    h.write("ui/opts/index.ts", "export interface Options { mode?: string; debug?: boolean; verbose?: boolean }\nexport type Settings = { a: string } & { retries?: number };\n");
    let (changes, text) = verdicts(&h);
    assert_eq!(verdict_of(&changes, "Options.verbose"), "feature", "{text}");
    assert_eq!(verdict_of(&changes, "Settings"), "breaking", "{text}");
    h.write("ui/opts/index.ts", "export interface Options { mode?: string }\nexport type Settings = { a: string } & { retries?: number; label?: string; extra?: string };\n");
    let (changes, text) = verdicts(&h);
    assert_eq!(verdict_of(&changes, "Options.debug"), "breaking", "{text}");
    assert!(
        verdict_of(&changes, "Settings") == "compatible"
            || verdict_of(&changes, "Settings") == "feature",
        "{text}"
    );
}

/// A function's parameter is an input: widened is fine, narrowed breaks; its return is an output: narrowed is fine,
/// widened breaks; and a union losing a literal breaks the functions taking it, whose text didn't change.
#[test]
fn parameters_are_inputs_and_returns_are_outputs() {
    let src = "export type Size = 'sm' | 'md' | 'lg';\nexport function pad(size: Size): number { return 1; }\nexport function widen(x: string): void {}\nexport function narrow(x: string | number): void {}\nexport function out1(): string | number { return 1; }\nexport function out2(): string { return ''; }\n";
    let Some(h) = workspace("fns", src, false) else {
        return;
    };
    h.write(
        "ui/fns/index.ts",
        "export type Size = 'sm' | 'md';\nexport function pad(size: Size): number { return 1; }\nexport function widen(x: string | number): void {}\nexport function narrow(x: string): void {}\nexport function out1(): string { return ''; }\nexport function out2(): string | number { return 1; }\n",
    );
    let (changes, text) = verdicts(&h);
    assert_eq!(verdict_of(&changes, "widen"), "feature", "{text}");
    assert_eq!(verdict_of(&changes, "narrow"), "breaking", "{text}");
    assert_eq!(verdict_of(&changes, "out1"), "feature", "{text}");
    assert_eq!(verdict_of(&changes, "out2"), "breaking", "{text}");
    // the union: code creating a `Size` no longer fits, and `pad` (the same text) no longer takes `'lg'`
    assert_eq!(verdict_of(&changes, "Size"), "breaking", "{text}");
    assert_eq!(verdict_of(&changes, "pad"), "breaking", "{text}");
    h.judge_status_api();
    let status = h.bit("status");
    assert!(status.contains("⚠ breaking"), "{status}");
}

/// A change to a component's API that's safe for consumers is still shown in `bitx status`.
#[test]
fn status_shows_a_compatible_api_change() {
    let Some(h) = workspace("card", "type Base = { id: string };\nexport type CardProps = Base & { title?: string };\nexport function Card({ id }: CardProps) { return id; }\n", false) else {
        return;
    };
    h.write("ui/card/index.ts", "type Base = { id: string };\nexport type CardProps = Base & { title?: string; subtitle?: string };\nexport function Card({ id }: CardProps) { return id; }\n");
    h.judge_status_api();
    let status = h.bit("status");
    assert!(status.contains("· api compatible"), "{status}");
    assert!(
        !status.contains("breaking") && !status.contains("api review"),
        "{status}"
    );
}

/// What the audit of verdicts against consumer compilation found TypeScript's assignability can't see: a `?` on a
/// type that already holds `undefined`, an enum member's value (its literal prints by name), a method's parameter
/// (methods are compared bivariantly), a generic's constraint, and an alias's change reaching the functions using it.
#[test]
fn what_assignability_misses_is_judged_by_use() {
    let src = "export interface TipProps { content?: unknown; label: string; align?: 'start' | 'end'; hours: number }\n\
export enum TimeUnit { HOURS = 'hours', MINUTES = 'minutes' }\n\
export enum Heat { Low = 1, Medium = 2, High = 3 }\n\
export class Timer { static forHeat(heat: Heat): Timer { return new Timer(); } }\n\
export function groupBy<T, K extends keyof any>(xs: T[], key: (x: T) => K): Record<K, T[]> { return {} as Record<K, T[]>; }\n\
export function pick<T extends string>(xs: T[]): T { return xs[0]; }\n\
export type OrderStatus = 'new' | 'baking' | 'done';\n\
export function track(id: string): OrderStatus { return 'new'; }\n\
export type Currency = 'USD' | 'EUR';\n\
export function money(cents: number, currency: Currency): number { return cents; }\n";
    let Some(h) = workspace("audit", src, false) else {
        return;
    };
    h.write(
        "ui/audit/index.ts",
        &src.replace("content?: unknown", "content: unknown")
            .replace(
                "align?: 'start' | 'end'",
                "align?: 'start' | 'end' | 'stretch'",
            )
            .replace("hours: number", "hours?: number")
            .replace("MINUTES = 'minutes'", "MINUTES = 'mins'")
            .replace("Low = 1", "Low = 0")
            .replace(
                "forHeat(heat: Heat)",
                "forHeat(heat: Heat.Low | Heat.Medium)",
            )
            .replace("K extends keyof any", "K extends string")
            .replace("pick<T extends string>", "pick<T extends string | number>")
            .replace(
                "'new' | 'baking' | 'done'",
                "'new' | 'baking' | 'done' | 'cancelled'",
            )
            .replace("'USD' | 'EUR'", "'USD'"),
    );
    let (changes, text) = verdicts(&h);
    for (name, want) in [
        ("TipProps.content", "breaking"),
        ("TipProps.align", "feature"),
        ("TipProps.hours", "feature"),
        ("TimeUnit.MINUTES", "breaking"),
        ("Heat.Low", "breaking"),
        ("Timer.forHeat", "breaking"),
        ("groupBy", "breaking"),
        ("pick", "feature"),
        ("track", "breaking"),
        ("money", "breaking"),
    ] {
        assert_eq!(verdict_of(&changes, name), want, "{name}: {text}");
    }
    assert!(!text.contains("with `any` in it"), "{text}");
}

/// A type changed in another component, the dependent's text the same: the dependent's exports are compared through
/// it - against the other component's old version, not its edited files.
#[test]
fn a_type_narrowed_in_another_component_reaches_the_components_using_it() {
    let Some(h) = workspace("tooltip", "export interface TooltipProps { placement?: 'top' | 'right' | 'bottom' | 'left'; content?: string }\n", false) else {
        return;
    };
    h.write(
        "ui/button/index.ts",
        "import type { TooltipProps } from '@my-scope/tooltip';\nexport interface ButtonProps { label: string; tooltip?: Omit<TooltipProps, 'content'> }\nexport function Button(p: ButtonProps): string { return p.label; }\nexport function size(n: number): number { return n; }\n",
    );
    h.bit("add ui/button");
    h.bit("link");
    h.bit("tag -m second");
    h.write("ui/tooltip/index.ts", "export interface TooltipProps { placement?: 'top' | 'right' | 'bottom'; content?: string }\n");
    let v = h.json("api --diff button");
    let text = v.to_string();
    let changes: Vec<(String, String, String)> = v
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["changes"].as_array().cloned().unwrap_or_default())
        .map(|c| {
            (
                c["name"].as_str().unwrap_or_default().to_string(),
                c["verdict"].as_str().unwrap_or_default().to_string(),
                c["reason"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    assert_eq!(verdict_of(&changes, "ButtonProps"), "breaking", "{text}");
    assert_eq!(verdict_of(&changes, "Button"), "breaking", "{text}");
    assert_eq!(verdict_of(&changes, "size"), "absent", "{text}");
    assert!(text.contains("through `@my-scope/tooltip`"), "{text}");
    // the tooltip itself, judged against its own version
    let tip = h.json("api --diff tooltip").to_string();
    assert!(tip.contains("breaking"), "{tip}");
}
