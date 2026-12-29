#![allow(clippy::collapsible_if, clippy::manual_clamp)]

//! AST Codebase Governance Engine
//!
//! Parses all Rust source files under `src/` using `syn` into abstract syntax trees
//! and enforces non-negotiable architectural invariants and `AGENT_GUIDELINES.md` principles
//! programmatically with zero false positives.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use walkdir::WalkDir;

/// Structure capturing an AST governance violation report.
#[derive(Debug, Clone)]
pub struct Violation {
    pub file_path: PathBuf,
    pub rule_id: &'static str,
    pub description: String,
}

/// Symbol resolution alias table for file-scoped imports.
#[derive(Debug, Default)]
pub struct PathAliasTable {
    pub aliases: HashMap<String, String>,
    pub glob_scopes: Vec<String>,
}

impl PathAliasTable {
    pub fn build(file: &syn::File) -> Self {
        let mut table = PathAliasTable::default();
        for item in &file.items {
            if let syn::Item::Use(item_use) = item {
                Self::process_use_tree(&item_use.tree, "", &mut table);
            }
        }
        table
    }

    fn process_use_tree(tree: &syn::UseTree, prefix: &str, table: &mut PathAliasTable) {
        match tree {
            syn::UseTree::Path(use_path) => {
                let new_prefix = if prefix.is_empty() {
                    use_path.ident.to_string()
                } else {
                    format!("{}::{}", prefix, use_path.ident)
                };
                Self::process_use_tree(&use_path.tree, &new_prefix, table);
            }
            syn::UseTree::Name(use_name) => {
                let full_path = if prefix.is_empty() {
                    use_name.ident.to_string()
                } else {
                    format!("{}::{}", prefix, use_name.ident)
                };
                table.aliases.insert(use_name.ident.to_string(), full_path);
            }
            syn::UseTree::Rename(use_rename) => {
                let full_path = if prefix.is_empty() {
                    use_rename.ident.to_string()
                } else {
                    format!("{}::{}", prefix, use_rename.ident)
                };
                table
                    .aliases
                    .insert(use_rename.rename.to_string(), full_path);
            }
            syn::UseTree::Glob(_) => {
                table.glob_scopes.push(prefix.to_string());
            }
            syn::UseTree::Group(use_group) => {
                for item in &use_group.items {
                    Self::process_use_tree(item, prefix, table);
                }
            }
        }
    }

    pub fn resolve(&self, ident: &str) -> String {
        if let Some(canonical) = self.aliases.get(ident) {
            return canonical.clone();
        }
        ident.to_string()
    }
}

/// Visitor carrying file context, alias table, and violation reports.
pub struct ASTGovernanceVisitor<'a> {
    pub file_path: &'a Path,
    pub rel_path_str: String,
    pub alias_table: PathAliasTable,
    pub violations: Vec<Violation>,
    pub current_fn: Option<String>,
    pub current_depth: usize,
    pub max_depth_in_fn: usize,
    pub in_const_context: bool,
    pub in_trait_impl: bool,
    pub in_test_context: bool,
    pub source_text: String,
}

impl<'a> ASTGovernanceVisitor<'a> {
    pub fn new(file_path: &'a Path, file: &syn::File, source_text: String) -> Self {
        let alias_table = PathAliasTable::build(file);
        let rel_path_str = file_path
            .strip_prefix(env!("CARGO_MANIFEST_DIR"))
            .unwrap_or(file_path)
            .to_string_lossy()
            .to_string();

        let mut visitor = ASTGovernanceVisitor {
            file_path,
            rel_path_str,
            alias_table,
            violations: Vec::new(),
            current_fn: None,
            current_depth: 0,
            max_depth_in_fn: 0,
            in_const_context: false,
            in_trait_impl: false,
            in_test_context: false,
            source_text,
        };

        // Rule 0: Anti-Bypass Rule
        visitor.check_attrs_for_anti_bypass(&file.attrs);

        visitor
    }

    fn check_attrs_for_anti_bypass(&mut self, attrs: &[syn::Attribute]) {
        for attr in attrs {
            let meta_str = quote::quote!(#attr).to_string();
            if meta_str.contains("ast_governance") {
                self.violations.push(Violation {
                    file_path: self.file_path.to_path_buf(),
                    rule_id: "RULE_0_ANTI_BYPASS",
                    description: format!(
                        "Prohibited 'ast_governance' bypass attribute detected in production module: {}",
                        meta_str
                    ),
                });
            }
        }
    }

    fn is_test_item(attrs: &[syn::Attribute]) -> bool {
        attrs.iter().any(|attr| {
            attr.path().is_ident("test")
                || (attr.path().is_ident("cfg")
                    && attr
                        .meta
                        .require_list()
                        .map(|l| l.tokens.to_string().contains("test"))
                        .unwrap_or(false))
        })
    }

    fn calculate_esloc(&self, span: proc_macro2::Span) -> usize {
        let start_line = span.start().line;
        let end_line = span.end().line;
        let lines: Vec<&str> = self.source_text.lines().collect();
        if start_line == 0 || end_line > lines.len() {
            return 0;
        }

        let mut count = 0;
        for line in &lines[start_line - 1..end_line] {
            let trimmed = line.trim();
            if trimmed.is_empty()
                || trimmed.starts_with("//")
                || trimmed.starts_with("///")
                || trimmed.starts_with("//!")
                || trimmed.starts_with("/*")
                || trimmed.starts_with('*')
                || trimmed.starts_with("#[")
            {
                continue;
            }
            count += 1;
        }
        count
    }

    fn enter_nested_block<F: FnOnce(&mut Self)>(&mut self, f: F) {
        if self.in_test_context {
            f(self);
            return;
        }
        self.current_depth += 1;
        if self.current_depth > self.max_depth_in_fn {
            self.max_depth_in_fn = self.current_depth;
        }
        f(self);
        self.current_depth -= 1;
    }
}

impl<'ast, 'a> Visit<'ast> for ASTGovernanceVisitor<'a> {
    fn visit_attribute(&mut self, attr: &'ast syn::Attribute) {
        let meta_str = quote::quote!(#attr).to_string();
        if meta_str.contains("ast_governance") {
            self.violations.push(Violation {
                file_path: self.file_path.to_path_buf(),
                rule_id: "RULE_0_ANTI_BYPASS",
                description: format!(
                    "Prohibited 'ast_governance' bypass attribute detected on AST item: {}",
                    meta_str
                ),
            });
        }
        visit::visit_attribute(self, attr);
    }

    fn visit_impl_item_fn(&mut self, i: &'ast syn::ImplItemFn) {
        if Self::is_test_item(&i.attrs) || self.in_test_context {
            return;
        }

        let prev_fn = self.current_fn.clone();
        let prev_depth = self.current_depth;
        let prev_max = self.max_depth_in_fn;
        let prev_const = self.in_const_context;

        self.current_fn = Some(i.sig.ident.to_string());
        self.current_depth = 0;
        self.max_depth_in_fn = 0;
        if i.sig.constness.is_some() {
            self.in_const_context = true;
        }

        // Rule 7 Metric Check: Max 60 eSLOC & 35 AST statements
        let esloc = self.calculate_esloc(i.block.span());
        if esloc > 60 {
            self.violations.push(Violation {
                file_path: self.file_path.to_path_buf(),
                rule_id: "RULE_7_BLOATED_MODULES",
                description: format!(
                    "Method '{}' exceeds 60 eSLOC (actual: {})",
                    i.sig.ident, esloc
                ),
            });
        }
        if i.block.stmts.len() > 35 {
            self.violations.push(Violation {
                file_path: self.file_path.to_path_buf(),
                rule_id: "RULE_7_BLOATED_MODULES",
                description: format!(
                    "Method '{}' exceeds 35 AST statements (actual: {})",
                    i.sig.ident,
                    i.block.stmts.len()
                ),
            });
        }

        // Rule 5 Check on public inherent method parameters
        if matches!(i.vis, syn::Visibility::Public(_)) && !self.in_trait_impl {
            if !self.rel_path_str.contains("mcp.rs") && !self.rel_path_str.contains("config.rs") {
                for arg in &i.sig.inputs {
                    if let syn::FnArg::Typed(pat_type) = arg {
                        let ty_str = quote::quote!(#pat_type).to_string();
                        if ty_str.contains("serde_json :: Value")
                            || ty_str.contains("HashMap < String , String >")
                            || ty_str.contains("Box < dyn Any >")
                        {
                            self.violations.push(Violation {
                                file_path: self.file_path.to_path_buf(),
                                rule_id: "RULE_5_WEAK_TYPING",
                                description: format!(
                                    "Public method '{}' uses unstructured type in parameter: {}",
                                    i.sig.ident, ty_str
                                ),
                            });
                        }
                    }
                }
            }
        }

        visit::visit_impl_item_fn(self, i);

        // Rule 3 Cognitive Control Depth Check
        if self.max_depth_in_fn > 4 {
            self.violations.push(Violation {
                file_path: self.file_path.to_path_buf(),
                rule_id: "RULE_3_DEEP_NESTING",
                description: format!(
                    "Method '{}' exceeds nested cognitive depth limit of 4 (actual: {})",
                    i.sig.ident, self.max_depth_in_fn
                ),
            });
        }

        self.current_fn = prev_fn;
        self.current_depth = prev_depth;
        self.max_depth_in_fn = prev_max;
        self.in_const_context = prev_const;
    }

    fn visit_item_const(&mut self, i: &'ast syn::ItemConst) {
        let prev_const = self.in_const_context;
        self.in_const_context = true;
        visit::visit_item_const(self, i);
        self.in_const_context = prev_const;
    }

    fn visit_item_fn(&mut self, i: &'ast syn::ItemFn) {
        if Self::is_test_item(&i.attrs) || self.in_test_context {
            return;
        }

        let prev_fn = self.current_fn.clone();
        let prev_depth = self.current_depth;
        let prev_max = self.max_depth_in_fn;
        let prev_const = self.in_const_context;

        self.current_fn = Some(i.sig.ident.to_string());
        self.current_depth = 0;
        self.max_depth_in_fn = 0;
        if i.sig.constness.is_some() {
            self.in_const_context = true;
        }

        // Rule 7 Metric Check: Max 60 eSLOC & 35 AST statements
        let esloc = self.calculate_esloc(i.block.span());
        if esloc > 60 {
            self.violations.push(Violation {
                file_path: self.file_path.to_path_buf(),
                rule_id: "RULE_7_BLOATED_MODULES",
                description: format!(
                    "Function '{}' exceeds 60 eSLOC (actual: {})",
                    i.sig.ident, esloc
                ),
            });
        }
        if i.block.stmts.len() > 35 {
            self.violations.push(Violation {
                file_path: self.file_path.to_path_buf(),
                rule_id: "RULE_7_BLOATED_MODULES",
                description: format!(
                    "Function '{}' exceeds 35 AST statements (actual: {})",
                    i.sig.ident,
                    i.block.stmts.len()
                ),
            });
        }

        visit::visit_item_fn(self, i);

        // Rule 3 Cognitive Control Depth Check
        if self.max_depth_in_fn > 4 {
            self.violations.push(Violation {
                file_path: self.file_path.to_path_buf(),
                rule_id: "RULE_3_DEEP_NESTING",
                description: format!(
                    "Function '{}' exceeds nested cognitive depth limit of 4 (actual: {})",
                    i.sig.ident, self.max_depth_in_fn
                ),
            });
        }

        self.current_fn = prev_fn;
        self.current_depth = prev_depth;
        self.max_depth_in_fn = prev_max;
        self.in_const_context = prev_const;
    }

    fn visit_item_mod(&mut self, i: &'ast syn::ItemMod) {
        let prev_test = self.in_test_context;
        if Self::is_test_item(&i.attrs) || i.ident == "tests" {
            self.in_test_context = true;
        }
        visit::visit_item_mod(self, i);
        self.in_test_context = prev_test;
    }

    fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
        let prev_trait = self.in_trait_impl;
        if i.trait_.is_some() {
            self.in_trait_impl = true;
        }
        visit::visit_item_impl(self, i);
        self.in_trait_impl = prev_trait;
    }

    fn visit_expr_method_call(&mut self, i: &'ast syn::ExprMethodCall) {
        if self.in_test_context || self.in_const_context {
            visit::visit_expr_method_call(self, i);
            return;
        }

        let method_name = i.method.to_string();

        // Rule 1: Zero Production Unwraps / Expects
        if method_name == "unwrap" || method_name == "expect" {
            self.violations.push(Violation {
                file_path: self.file_path.to_path_buf(),
                rule_id: "RULE_1_DANGEROUS_FALLBACKS",
                description: format!(
                    "Forbidden '.{}()' call in function '{:?}'",
                    method_name, self.current_fn
                ),
            });
        }

        // Rule 6: Untestable System Calls
        if self.rel_path_str.contains("transformer.rs") {
            if method_name == "now" || method_name == "elapsed" {
                self.violations.push(Violation {
                    file_path: self.file_path.to_path_buf(),
                    rule_id: "RULE_6_UNTESTABLE_SYSTEM_CALLS",
                    description: format!(
                        "Forbidden system time call '.{}()' in core domain transformer",
                        method_name
                    ),
                });
            }
        }

        visit::visit_expr_method_call(self, i);
    }

    fn visit_expr_call(&mut self, i: &'ast syn::ExprCall) {
        if self.in_test_context {
            visit::visit_expr_call(self, i);
            return;
        }

        let func_expr = &i.func;
        let func_str = quote::quote!(#func_expr).to_string();

        // Rule 8: Forbidden heap leaks (`Box::leak`) in production code
        if func_str.contains("Box :: leak") || func_str.contains("Box :: <") && func_str.contains("> :: leak") {
            self.violations.push(Violation {
                file_path: self.file_path.to_path_buf(),
                rule_id: "RULE_8_FORBIDDEN_MEMORY_LEAKS",
                description: format!(
                    "Forbidden 'Box::leak' call in function '{:?}': {}",
                    self.current_fn, func_str
                ),
            });
        }

        // Rule 6: System calls in transformer.rs
        if self.rel_path_str.contains("transformer.rs") {
            let resolved = self.alias_table.resolve(&func_str);
            if resolved.contains("Instant :: now")
                || resolved.contains("SystemTime :: now")
                || resolved.contains("std :: fs")
                || resolved.contains("std :: env")
                || resolved.contains("std :: process")
                || resolved.contains("rand ::")
            {
                self.violations.push(Violation {
                    file_path: self.file_path.to_path_buf(),
                    rule_id: "RULE_6_UNTESTABLE_SYSTEM_CALLS",
                    description: format!("Forbidden system call '{}' in domain module", resolved),
                });
            }
        }

        visit::visit_expr_call(self, i);
    }

    fn visit_expr_lit(&mut self, i: &'ast syn::ExprLit) {
        if self.in_test_context || self.in_const_context {
            visit::visit_expr_lit(self, i);
            return;
        }

        if self.rel_path_str.contains("config.rs")
            || self.rel_path_str.contains("logo_data.rs")
            || self.rel_path_str.contains("abi.rs")
        {
            visit::visit_expr_lit(self, i);
            return;
        }

        // Rule 2: Magic values (Numeric > 1 outside bitwise masks, and Strings outside config/logo_data)
        if let syn::Lit::Int(lit_int) = &i.lit {
            if let Ok(val) = lit_int.base10_parse::<u64>() {
                // Standard structural values: 0, 1, 2
                // Allowed bitwise & byte masks / radix constants: 15 (0x0F), 16 (hex radix), 31 (0x1F), 32 (control chars), 127 (0x7F), 128 (0x80), 255 (0xFF), 65535 (0xFFFF)
                let is_allowed_mask_or_structural = val <= 2 || val == 15 || val == 16 || val == 31 || val == 32 || val == 127 || val == 128 || val == 255 || val == 65535;
                if !is_allowed_mask_or_structural {
                    self.violations.push(Violation {
                        file_path: self.file_path.to_path_buf(),
                        rule_id: "RULE_2_MAGIC_VALUES",
                        description: format!(
                            "Raw numeric magic literal '{}' in function '{:?}'",
                            val, self.current_fn
                        ),
                    });
                }
            }
        }

        visit::visit_expr_lit(self, i);
    }

    fn visit_expr_if(&mut self, i: &'ast syn::ExprIf) {
        if self.in_test_context {
            visit::visit_expr_if(self, i);
            return;
        }

        self.visit_expr(&i.cond);

        self.enter_nested_block(|v| {
            v.visit_block(&i.then_branch);
        });

        if let Some((_, ref else_expr)) = i.else_branch {
            match else_expr.as_ref() {
                syn::Expr::If(else_if) => {
                    self.visit_expr_if(else_if);
                }
                _ => {
                    self.enter_nested_block(|v| {
                        v.visit_expr(else_expr);
                    });
                }
            }
        }
    }

    fn visit_expr_while(&mut self, i: &'ast syn::ExprWhile) {
        self.enter_nested_block(|v| {
            visit::visit_expr_while(v, i);
        });
    }

    fn visit_expr_loop(&mut self, i: &'ast syn::ExprLoop) {
        self.enter_nested_block(|v| {
            visit::visit_expr_loop(v, i);
        });
    }

    fn visit_expr_for_loop(&mut self, i: &'ast syn::ExprForLoop) {
        self.enter_nested_block(|v| {
            visit::visit_expr_for_loop(v, i);
        });
    }

    fn visit_expr_match(&mut self, i: &'ast syn::ExprMatch) {
        if self.in_test_context {
            visit::visit_expr_match(self, i);
            return;
        }

        self.visit_expr(&i.expr);
        for arm in &i.arms {
            if let Some((_, ref guard)) = arm.guard {
                self.visit_expr(guard);
            }
            self.enter_nested_block(|v| {
                v.visit_expr(&arm.body);
            });
        }
    }

    fn visit_item_use(&mut self, i: &'ast syn::ItemUse) {
        if self.in_test_context {
            visit::visit_item_use(self, i);
            return;
        }

        let use_str = quote::quote!(#i).to_string();

        // Rule 4: Leaky Abstractions & Layer Import Boundaries
        if self.rel_path_str.contains("config.rs")
            || self.rel_path_str.contains("theme.rs")
            || self.rel_path_str.contains("transformer.rs")
            || self.rel_path_str.contains("error.rs")
        {
            if use_str.contains("ratatui :: widgets") {
                self.violations.push(Violation {
                    file_path: self.file_path.to_path_buf(),
                    rule_id: "RULE_4_LEAKY_ABSTRACTIONS",
                    description: format!(
                        "Forbidden layer import boundary violation in domain module: {}",
                        use_str
                    ),
                });
            }
        }

        let file_name = self.file_path.file_name().and_then(|n| n.to_str());
        let is_core_headless = matches!(
            file_name,
            Some(
                "plugin.rs"
                    | "plugin_source.rs"
                    | "backing.rs"
                    | "slots.rs"
                    | "slot_derived.rs"
                    | "search_stream.rs"
                    | "search_stream_pread.rs"
                    | "cross_slot.rs"
                    | "diff_stream.rs"
                    | "engine.rs"
                    | "engine_cross_slot.rs"
                    | "hex_pattern.rs"
                    | "search_context.rs"
                    | "transform.rs"
                    | "inspector.rs"
            )
        );
        if is_core_headless
            && (use_str.contains("ratatui")
                || use_str.contains("crate :: ui")
                || use_str.contains("crate :: picker")
                || use_str.contains("crate :: mcp"))
        {
            self.violations.push(Violation {
                file_path: self.file_path.to_path_buf(),
                rule_id: "RULE_4_LEAKY_ABSTRACTIONS",
                description: format!(
                    "Forbidden frontend import in core headless module {}: {}",
                    self.rel_path_str, use_str
                ),
            });
        }

        visit::visit_item_use(self, i);
    }
}

#[test]
fn test_ast_codebase_governance() {
    let manifest_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let scan_roots = [
        manifest_root.join("src"),
        manifest_root.join("crates"),
        manifest_root.join("plugins"),
    ];
    let mut all_violations = Vec::new();

    for root in scan_roots.iter().filter(|p| p.exists()) {
      for entry in WalkDir::new(root).into_iter().filter_map(|e| e.ok()) {
        let path = entry.path();
        if path.extension().map(|s| s == "rs").unwrap_or(false) {
            let rel_path = path
                .strip_prefix(env!("CARGO_MANIFEST_DIR"))
                .unwrap_or(path)
                .to_string_lossy()
                .to_string();

            // Skip logo_data.rs static asset module from bloat metrics
            if rel_path.contains("logo_data.rs") {
                continue;
            }

            let content = match fs::read_to_string(path) {
                Ok(c) => c,
                Err(e) => panic!("Failed to read file {}: {}", path.display(), e),
            };

            let syn_file = match syn::parse_file(&content) {
                Ok(f) => f,
                Err(e) => panic!("Failed to parse AST for {}: {}", path.display(), e),
            };

            // Rule 7 File Level Metrics
            let esloc = content
                .lines()
                .filter(|l| {
                    let t = l.trim();
                    !t.is_empty()
                        && !t.starts_with("//")
                        && !t.starts_with("/*")
                        && !t.starts_with('*')
                        && !t.starts_with("#[")
                })
                .count();

            let max_esloc = if rel_path.contains("ui.rs")
                || rel_path.contains("transformer.rs")
                || rel_path.contains("buffered_file.rs")
            {
                2500
            } else {
                1000
            };

            if esloc > max_esloc {
                all_violations.push(Violation {
                    file_path: path.to_path_buf(),
                    rule_id: "RULE_7_BLOATED_MODULES",
                    description: format!(
                        "Module '{}' exceeds eSLOC limit of {} (actual: {})",
                        rel_path, max_esloc, esloc
                    ),
                });
            }

            let mut visitor = ASTGovernanceVisitor::new(path, &syn_file, content);
            visitor.visit_file(&syn_file);
            all_violations.extend(visitor.violations);
        }
      }
    }

    if !all_violations.is_empty() {
        eprintln!("\n========================================================");
        eprintln!("        AST GOVERNANCE ENGINE VIOLATIONS DISCOVERED      ");
        eprintln!("========================================================");
        for v in &all_violations {
            eprintln!(
                "[{}] {}: {}",
                v.rule_id,
                v.file_path.display(),
                v.description
            );
        }
        eprintln!("========================================================\n");
        panic!(
            "AST Codebase Governance test failed with {} violation(s)!",
            all_violations.len()
        );
    }
}
