//! Clippy checks bare wildcards, but naming the wildcard silences both
//! checks. Require a concrete type on intentionally held call results so
//! rustc verifies that the value is a guard, not an unhandled Result.
use std::{path::Path, process::Command};
use syn::{
    Expr, Pat, Type,
    visit::{self, Visit},
};

#[derive(Default)]
struct Bindings(Vec<(usize, String)>);

fn named(pattern: &Pat) -> Option<&syn::Ident> {
    match pattern {
        Pat::Ident(binding) if binding.ident.to_string().starts_with('_') => Some(&binding.ident),
        Pat::Type(typed) => named(&typed.pat),
        Pat::Paren(group) => named(&group.pat),
        _ => None,
    }
}

fn call(expr: &Expr) -> bool {
    match expr {
        Expr::Call(_) | Expr::Await(_) => true,
        Expr::MethodCall(m) => m.method != "unwrap" && m.method != "expect",
        Expr::Paren(group) => call(&group.expr),
        Expr::Group(group) => call(&group.expr),
        _ => false,
    }
}

impl Visit<'_> for Bindings {
    fn visit_local(&mut self, local: &syn::Local) {
        if let Some(name) = named(&local.pat)
            && let Some(init) = &local.init
            && call(&init.expr)
        {
            let concrete = matches!(&local.pat, Pat::Type(t)
                if matches!(&*t.ty, Type::Path(path) if path.path.segments.last().is_some_and(|s| s.ident != "Result")));
            if !concrete {
                self.0.push((name.span().start().line, format!("handle the result bound to {name} or give a lifetime guard its concrete type")));
            }
        }
        visit::visit_local(self, local);
    }

    fn visit_expr_method_call(&mut self, method: &syn::ExprMethodCall) {
        if method.method == "map_err"
            && let Some(Expr::Closure(closure)) = method.args.first()
            && let Some(name) = closure.inputs.first().and_then(named)
        {
            self.0.push((
                name.span().start().line,
                format!("use the cause {name} or handle the error explicitly"),
            ));
        }
        visit::visit_expr_method_call(self, method);
    }
}

pub(super) fn check(root: &Path) -> crate::Result {
    let files = Command::new("git")
        .current_dir(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            "*.rs",
        ])
        .output()
        .map_err(|e| format!("list Rust files: {e}"))?;
    if !files.status.success() {
        return Err(String::from_utf8_lossy(&files.stderr).into_owned().into());
    }
    let mut errors = Vec::new();
    for path in std::str::from_utf8(&files.stdout)
        .map_err(|e| e.to_string())?
        .split_terminator('\0')
    {
        let text = std::fs::read_to_string(root.join(path)).map_err(|e| format!("{path}: {e}"))?;
        if !text.contains("let _") && !text.contains("let mut _") && !text.contains("map_err") {
            continue;
        }
        let file = syn::parse_file(&text).map_err(|e| format!("{path}: {e}"))?;
        let mut bindings = Bindings::default();
        bindings.visit_file(&file);
        for (line, problem) in bindings.0 {
            errors.push(format!("{path}:{line}: {problem}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n").into())
    }
}

#[cfg(test)]
mod tests;
