//! Hand-written recursive-descent parser for the Ember subset.
//!
//! Surface grammar (informal):
//!
//!   Program := (TypeDef | FnDef)*
//!   TypeDef := 'type' Ident '{' ( 'case' Ident ( '(' Type (',' Type)* ')' )? )* '}'
//!   FnDef   := 'fn' Ident '(' Params ')' ( '->' Type )? Block
//!   Params  := ( Ident ':' Type ( ',' Ident ':' Type )* )?
//!   Type    := 'Int' | 'Bool' | 'Unit' | '(' ')' | Ident
//!            | 'inout' Type
//!            | 'Dict' '<' Type ',' Type '>'
//!   Block   := '{' Stmt* '}'
//!   Stmt    := 'let' Ident '=' Expr
//!            | 'var' Ident '=' Expr
//!            | Ident '=' Expr
//!            | Expr
//!   Expr    := Match | '&' Ident | Call
//!   Call    := Atom ( '(' Args ')' )?
//!   Atom    := IntLit | 'true' | 'false' | '(' ')' | '(' Expr ')'
//!            | Ident | Ident '::' Ident ( '(' Args ')' )?
//!            | Block
//!   Match   := 'match' Expr '{' Arm* '}'
//!   Arm     := Pattern '=>' Expr ( ',' )?
//!   Pattern := '_' | Ident | '.' Ident ( '(' Pattern (',' Pattern)* ')' )?

use crate::ast::*;
use crate::lexer::Token;

pub struct Parser {
    tokens: Vec<Token>,
    /// 1-based source line per token, same length as `tokens`. Used
    /// to attach "line N: " to error messages at the point the
    /// parser got stuck.
    lines: Vec<u32>,
    pos: usize,
    /// Whether to recognize `Ident { ... }` as a trailing-closure call.
    /// Disabled inside `match` scrutinees and `if` conditions so their
    /// braces don't get eaten as closure bodies.
    allow_trailing_closure: bool,
}

impl Parser {
    pub fn new(tokens: Vec<Token>) -> Self {
        let lines = vec![1u32; tokens.len()];
        Self {
            tokens,
            lines,
            pos: 0,
            allow_trailing_closure: true,
        }
    }

    pub fn with_lines(tokens: Vec<Token>, lines: Vec<u32>) -> Self {
        Self {
            tokens,
            lines,
            pos: 0,
            allow_trailing_closure: true,
        }
    }

    /// 1-based source line of the current token (or the last token
    /// if we're past the end). Used when formatting errors.
    pub fn current_line(&self) -> u32 {
        if self.lines.is_empty() { return 0; }
        let idx = self.pos.min(self.lines.len() - 1);
        self.lines[idx]
    }

    // ─── helpers ────────────────────────────────────────────

    fn peek(&self) -> &Token { &self.tokens[self.pos] }

    fn advance(&mut self) -> Token {
        let t = self.tokens[self.pos].clone();
        self.pos += 1;
        t
    }

    fn check(&self, t: &Token) -> bool {
        std::mem::discriminant(self.peek()) == std::mem::discriminant(t)
    }

    fn expect(&mut self, t: Token) -> Result<(), String> {
        if self.check(&t) {
            self.advance();
            Ok(())
        } else {
            Err(format!("expected {:?}, got {:?}", t, self.peek()))
        }
    }

    fn parse_ident(&mut self) -> Result<String, String> {
        match self.peek() {
            Token::Ident(_) => {
                if let Token::Ident(s) = self.advance() { Ok(s) } else { unreachable!() }
            }
            t => Err(format!("expected identifier, got {:?}", t)),
        }
    }

    // ─── program ────────────────────────────────────────────

    pub fn parse_program(&mut self) -> Result<Program, String> {
        self.parse_program_impl().map_err(|e| {
            // Wrap bare parser errors with the current token's line so
            // the driver can surface location info without threading
            // spans through every AST node.
            format!("line {}: {}", self.current_line(), e)
        })
    }

    fn parse_program_impl(&mut self) -> Result<Program, String> {
        let mut prog = Program::new();
        while !matches!(self.peek(), Token::Eof) {
            // Skip parse-and-ignore modifiers at top level (`pub`, `async`).
            // They don't affect typing in this prototype.
            while matches!(self.peek(), Token::Pub | Token::Async) {
                self.advance();
            }

            match self.peek() {
                Token::Fn => {
                    let (name, sig, body) = self.parse_fn_def()?;
                    prog.add_fn_def(&name, sig, body);
                }
                Token::Type => {
                    self.parse_type_or_record_def(&mut prog)?;
                }
                Token::Actor => {
                    // Treat `actor Foo { var f: T ... }` like a record type,
                    // hoisting method signatures with a synthetic `self`.
                    let def = self.parse_actor_as_record_and_register(&mut prog)?;
                    prog.add_record(def);
                }
                Token::Impl => {
                    self.parse_impl_block(&mut prog)?;
                }
                Token::Ident(s) if s == "test" => {
                    // `test "name" { body }` — parse and discard.
                    self.advance(); // `test`
                    if matches!(self.peek(), Token::StringLit(_)) {
                        self.advance();
                    }
                    // Parse (and discard) a brace-balanced body.
                    if matches!(self.peek(), Token::LBrace) {
                        self.advance();
                        let mut depth: i32 = 1;
                        while depth > 0 && !matches!(self.peek(), Token::Eof) {
                            match self.peek() {
                                Token::LBrace => depth += 1,
                                Token::RBrace => depth -= 1,
                                _ => {}
                            }
                            self.advance();
                        }
                    }
                }
                Token::Import => {
                    // `import name` — single-ident form only for v1.
                    // Driver resolves `name` to `./name.em` and merges
                    // that module's top-level fns/types into this
                    // program. Dotted paths + braced sub-imports
                    // are syntactically accepted (consumed) but only
                    // the first segment is captured; packages are
                    // future work.
                    self.advance(); // `import`
                    let mut first: Option<String> = None;
                    loop {
                        if matches!(self.peek(), Token::Eof) { break; }
                        let name_tok = self.tokens.get(self.pos).cloned();
                        self.advance();
                        if first.is_none() {
                            if let Some(Token::Ident(s)) = name_tok {
                                first = Some(s);
                            }
                        }
                        if matches!(self.peek(), Token::Dot) {
                            if matches!(self.tokens.get(self.pos + 1), Some(Token::LBrace)) {
                                self.advance(); // `.`
                                self.advance(); // `{`
                                while !matches!(self.peek(), Token::RBrace | Token::Eof) {
                                    self.advance();
                                }
                                if matches!(self.peek(), Token::RBrace) { self.advance(); }
                                break;
                            } else {
                                self.advance(); // `.`
                            }
                        } else {
                            break;
                        }
                    }
                    if let Some(m) = first {
                        prog.imports.push(m);
                    }
                }
                t => return Err(format!("expected top-level item, got {:?}", t)),
            }
        }
        Ok(prog)
    }

    // ─── type / record def ──────────────────────────────────

    /// Handles both forms:
    ///   type Name { case V(T) case W }           -- sum type
    ///   type Name = { field: T, ... }             -- record alias
    fn parse_type_or_record_def(&mut self, prog: &mut Program) -> Result<(), String> {
        self.expect(Token::Type)?;
        let name = self.parse_ident()?;

        if matches!(self.peek(), Token::Eq) {
            // Record alias: `type Name = { fields }`
            self.advance(); // =
            self.expect(Token::LBrace)?;
            let fields = self.parse_field_list()?;
            self.expect(Token::RBrace)?;
            prog.add_record(RecordDef { name, fields });
            return Ok(());
        }

        // Sum type: `type Name { case ... }`
        self.expect(Token::LBrace)?;
        let mut variants = Vec::new();
        while !matches!(self.peek(), Token::RBrace) {
            self.expect(Token::Case)?;
            let vname = self.parse_ident()?;
            let payload = if matches!(self.peek(), Token::LParen) {
                self.advance();
                let mut tys = Vec::new();
                while !matches!(self.peek(), Token::RParen) {
                    // Records-in-variants: allow `msg: String` syntax,
                    // but we only consume the type (ignore the label).
                    if matches!(self.peek(), Token::Ident(_))
                        && matches!(self.tokens.get(self.pos + 1), Some(Token::Colon))
                    {
                        self.advance(); // label
                        self.advance(); // :
                    }
                    tys.push(self.parse_type()?);
                    if matches!(self.peek(), Token::Comma) { self.advance(); }
                }
                self.expect(Token::RParen)?;
                tys
            } else {
                vec![]
            };
            variants.push((vname, payload));
            if matches!(self.peek(), Token::Comma | Token::Semi) { self.advance(); }
        }
        self.expect(Token::RBrace)?;
        prog.add_type(TypeDef { name, variants });
        Ok(())
    }

    /// `actor Foo { var f: T ; fn m(args) -> R { ... } }` → parsed as a
    /// record type (for fields) plus hoisted signatures for methods.
    /// Method bodies are NOT type-checked (skipped via brace-balancing);
    /// we register only the signature with a synthetic `self: Foo` first
    /// param so method-call desugaring (`store.m(x)` → `m(store, x)`)
    /// resolves at the call site.
    fn parse_actor_as_record_and_register(
        &mut self,
        prog: &mut Program,
    ) -> Result<RecordDef, String> {
        self.expect(Token::Actor)?;
        let name = self.parse_ident()?;
        self.expect(Token::LBrace)?;
        let mut fields = Vec::new();
        while !matches!(self.peek(), Token::RBrace) {
            if matches!(self.peek(), Token::Var | Token::Let) {
                self.advance();
                let fname = self.parse_ident()?;
                self.expect(Token::Colon)?;
                let fty = self.parse_type()?;
                fields.push((fname, fty));
                if matches!(self.peek(), Token::Comma | Token::Semi) { self.advance(); }
            } else if matches!(self.peek(), Token::Fn | Token::Pub | Token::Async) {
                while matches!(self.peek(), Token::Pub | Token::Async) { self.advance(); }
                // Parse fn signature, skip body (by brace-balancing).
                self.expect(Token::Fn)?;
                let mname = self.parse_ident()?;
                self.expect(Token::LParen)?;
                let mut params: Vec<(String, Ty)> = Vec::new();
                while !matches!(self.peek(), Token::RParen) {
                    if matches!(self.peek(), Token::SelfKw) {
                        self.advance();
                        params.push(("self".into(), Ty::named(&name)));
                        if matches!(self.peek(), Token::Comma) { self.advance(); }
                        continue;
                    }
                    let pname = self.parse_ident()?;
                    self.expect(Token::Colon)?;
                    let pty = self.parse_type()?;
                    params.push((pname, pty));
                    if matches!(self.peek(), Token::Comma) { self.advance(); }
                }
                self.expect(Token::RParen)?;
                if matches!(self.peek(), Token::Throws) {
                    self.advance();
                    if matches!(
                        self.peek(),
                        Token::IntT | Token::BoolT | Token::StringT | Token::UnitT
                            | Token::LParen | Token::Inout | Token::DictT | Token::Ident(_)
                    ) {
                        let _ = self.parse_type()?;
                    }
                }
                let ret = if matches!(self.peek(), Token::ThinArrow) {
                    self.advance();
                    self.parse_type()?
                } else {
                    Ty::Unit
                };
                if matches!(self.peek(), Token::Throws) {
                    self.advance();
                    if matches!(
                        self.peek(),
                        Token::IntT | Token::BoolT | Token::StringT | Token::UnitT
                            | Token::LParen | Token::Inout | Token::DictT | Token::Ident(_)
                    ) {
                        let _ = self.parse_type()?;
                    }
                }
                // Skip the method body by matching braces.
                self.expect(Token::LBrace)?;
                let mut depth: i32 = 1;
                while depth > 0 && !matches!(self.peek(), Token::Eof) {
                    match self.peek() {
                        Token::LBrace => depth += 1,
                        Token::RBrace => depth -= 1,
                        _ => {}
                    }
                    self.advance();
                }
                // Prepend `self: ActorName` if not already present.
                let already_has_self = matches!(params.first(), Some((s, _)) if s == "self");
                let params_with_self: Vec<(String, Ty)> = if already_has_self {
                    params
                } else {
                    let mut v = vec![("self".into(), Ty::named(&name))];
                    v.extend(params);
                    v
                };
                prog.add_fn(&mname, FnSig { params: params_with_self, ret });
            } else {
                return Err(format!("unexpected in actor body: {:?}", self.peek()));
            }
        }
        self.expect(Token::RBrace)?;
        Ok(RecordDef { name, fields })
    }

    /// `impl Name { fn m(self, ...) -> T { body } ... }`. Methods are hoisted
    /// to top-level functions whose first param is named `self` and typed as
    /// the impl target. Method call `obj.m(args)` then desugars to
    /// `m(obj, args)` at parse time.
    fn parse_impl_block(&mut self, prog: &mut Program) -> Result<(), String> {
        self.expect(Token::Impl)?;
        let target = self.parse_ident()?;
        // Support `impl Trait for Type` and `impl Trait<Arg> for Type`.
        // Trait system isn't modeled; we just take the Type after `for`.
        if matches!(self.peek(), Token::Lt) {
            // Consume generic args: `<...>`.
            while !matches!(self.peek(), Token::Gt | Token::Eof) {
                self.advance();
            }
            if matches!(self.peek(), Token::Gt) {
                self.advance();
            }
        }
        let target = if matches!(self.peek(), Token::For) {
            self.advance();
            self.parse_ident()?
        } else {
            target
        };

        self.expect(Token::LBrace)?;
        while !matches!(self.peek(), Token::RBrace) {
            while matches!(self.peek(), Token::Pub | Token::Async) {
                self.advance();
            }
            let (name, mut sig, body) = self.parse_fn_def()?;
            // If first param is `self`, replace its type with the target.
            if let Some((pname, _)) = sig.params.first() {
                if pname == "self" {
                    let first = sig.params.remove(0);
                    sig.params.insert(0, (first.0, Ty::named(&target)));
                }
            }
            prog.add_fn_def(&name, sig, body);
        }
        self.expect(Token::RBrace)?;
        Ok(())
    }

    fn parse_field_list(&mut self) -> Result<Vec<(String, Ty)>, String> {
        let mut fields = Vec::new();
        while !matches!(self.peek(), Token::RBrace) {
            let fname = self.parse_ident()?;
            self.expect(Token::Colon)?;
            let fty = self.parse_type()?;
            fields.push((fname, fty));
            if matches!(self.peek(), Token::Comma | Token::Semi) { self.advance(); }
        }
        Ok(fields)
    }

    // ─── fn def ─────────────────────────────────────────────

    fn parse_fn_def(&mut self) -> Result<(String, FnSig, Expr), String> {
        self.expect(Token::Fn)?;
        let name = self.parse_ident()?;
        self.expect(Token::LParen)?;
        let mut params = Vec::new();
        while !matches!(self.peek(), Token::RParen) {
            // `self` param: no type; caller (impl block) fills in the target type.
            if matches!(self.peek(), Token::SelfKw) {
                self.advance();
                params.push(("self".to_string(), Ty::Unit));
                if matches!(self.peek(), Token::Comma) { self.advance(); }
                continue;
            }
            let pname = self.parse_ident()?;
            self.expect(Token::Colon)?;
            let pty = self.parse_type()?;
            params.push((pname, pty));
            if matches!(self.peek(), Token::Comma) { self.advance(); }
        }
        self.expect(Token::RParen)?;
        // Optional `throws` or `throws E` — parse and discard the error type
        // if present (skip when the next token starts a non-type).
        if matches!(self.peek(), Token::Throws) {
            self.advance();
            if matches!(
                self.peek(),
                Token::IntT | Token::BoolT | Token::StringT | Token::UnitT
                    | Token::LParen | Token::Inout | Token::DictT | Token::Ident(_)
            ) {
                let _ = self.parse_type()?;
            }
        }
        let ret = if matches!(self.peek(), Token::ThinArrow) {
            self.advance();
            self.parse_type()?
        } else {
            Ty::Unit
        };
        // Another optional `throws E` position (after `->`).
        if matches!(self.peek(), Token::Throws) {
            self.advance();
            let _ = self.parse_type()?;
        }
        let body = self.parse_block()?;
        Ok((name, FnSig { params, ret }, body))
    }

    // ─── type ───────────────────────────────────────────────

    fn parse_type(&mut self) -> Result<Ty, String> {
        match self.peek() {
            Token::IntT => { self.advance(); Ok(Ty::Int) }
            Token::BoolT => { self.advance(); Ok(Ty::Bool) }
            Token::StringT => { self.advance(); Ok(Ty::Str) }
            Token::UnitT => { self.advance(); Ok(Ty::Unit) }
            Token::LParen => {
                self.advance();
                if matches!(self.peek(), Token::RParen) {
                    self.advance();
                    Ok(Ty::Unit)
                } else {
                    let t = self.parse_type()?;
                    self.expect(Token::RParen)?;
                    Ok(t)
                }
            }
            Token::Inout => {
                self.advance();
                let inner = self.parse_type()?;
                // Placeholder region; check.rs instantiates fresh on fn entry.
                Ok(Ty::inout(999, inner))
            }
            Token::DictT => {
                self.advance();
                self.expect(Token::Lt)?;
                let k = self.parse_type()?;
                self.expect(Token::Comma)?;
                let v = self.parse_type()?;
                self.expect(Token::Gt)?;
                Ok(Ty::dict(k, v))
            }
            Token::Ident(_) => {
                // Dotted type paths like `json.DecodeError`, treated as a
                // single opaque Named type.
                let mut n = self.parse_ident()?;

                // `Array<T>` → Ty::Array(Box<T>). Bare `Array` stays
                // `Ty::Named("Array")` — the legacy form the
                // existing test corpus uses. Checker handles both.
                if n == "Array" && matches!(self.peek(), Token::Lt) {
                    self.advance();
                    let elem = self.parse_type()?;
                    self.expect(Token::Gt)?;
                    return Ok(Ty::array(elem));
                }

                // `Fn(t1, t2, ...) -> R` — first-class fn type.
                if n == "Fn" && matches!(self.peek(), Token::LParen) {
                    self.advance();
                    let mut params = Vec::new();
                    while !matches!(self.peek(), Token::RParen) {
                        params.push(self.parse_type()?);
                        if matches!(self.peek(), Token::Comma) { self.advance(); }
                    }
                    self.expect(Token::RParen)?;
                    self.expect(Token::ThinArrow)?;
                    let ret = self.parse_type()?;
                    return Ok(Ty::Fn(params, Box::new(ret)));
                }

                while matches!(self.peek(), Token::Dot) {
                    self.advance();
                    let next = self.parse_ident()?;
                    n = format!("{}.{}", n, next);
                }
                // Consume and discard generic type args: `Name<T1, T2>`.
                if matches!(self.peek(), Token::Lt) {
                    self.advance();
                    let mut depth: i32 = 1;
                    while depth > 0 && !matches!(self.peek(), Token::Eof) {
                        match self.peek() {
                            Token::Lt => depth += 1,
                            Token::Gt => depth -= 1,
                            _ => {}
                        }
                        self.advance();
                    }
                }
                Ok(Ty::named(&n))
            }
            t => Err(format!("expected type, got {:?}", t)),
        }
    }

    // ─── block + stmts ──────────────────────────────────────

    fn parse_block(&mut self) -> Result<Expr, String> {
        self.expect(Token::LBrace)?;
        let items = self.parse_stmt_list()?;
        self.expect(Token::RBrace)?;
        Ok(build_block(items))
    }

    /// Parse zero-or-more statements up to (but not including) the
    /// next `}`. Used for both fn/block bodies and lambda bodies so
    /// a lambda can contain `let`s and assignments, not just a
    /// single expression.
    fn parse_stmt_list(&mut self) -> Result<Vec<BlockItem>, String> {
        let mut items: Vec<BlockItem> = Vec::new();
        while !matches!(self.peek(), Token::RBrace) {
            items.push(self.parse_stmt()?);
            if matches!(self.peek(), Token::Semi) { self.advance(); }
        }
        Ok(items)
    }

    fn parse_stmt(&mut self) -> Result<BlockItem, String> {
        // `let` / `var` bindings
        if matches!(self.peek(), Token::Let | Token::Var) {
            let mutable = matches!(self.peek(), Token::Var);
            self.advance();
            let name = self.parse_ident()?;
            // Optional type annotation: `let x: T = ...`. When present,
            // the checker uses it to override the inferred value type in
            // structurally-compatible cases where the value is more
            // polymorphic (e.g. `{}` inferred as Dict<Never, Never>
            // gets promoted to the annotated Dict<String, Int>).
            let ann = if matches!(self.peek(), Token::Colon) {
                self.advance();
                Some(self.parse_type()?)
            } else {
                None
            };
            self.expect(Token::Eq)?;
            let value = self.parse_expr()?;
            return Ok(BlockItem::Bind { mutable, name, ann, value });
        }

        // `for (await)? ident[: T] in expr { body }` — Phase 14/21.
        if matches!(self.peek(), Token::For) {
            self.advance();
            if matches!(self.peek(), Token::Await) { self.advance(); }
            let var = self.parse_ident()?;
            let var_ty = if matches!(self.peek(), Token::Colon) {
                self.advance();
                Some(self.parse_type()?)
            } else { None };
            self.expect(Token::In)?;
            let saved = self.allow_trailing_closure;
            self.allow_trailing_closure = false;
            let iter = self.parse_expr()?;
            self.allow_trailing_closure = saved;
            let body = self.parse_block()?;
            return Ok(BlockItem::Plain(Expr::For {
                var,
                var_ty,
                iter: Box::new(iter),
                body: Box::new(body),
            }));
        }

        // Assignment: Ident `=` Expr (2-token lookahead)
        if matches!(self.peek(), Token::Ident(_))
            && matches!(self.tokens.get(self.pos + 1), Some(Token::Eq))
        {
            let name = self.parse_ident()?;
            self.expect(Token::Eq)?;
            let value = self.parse_expr()?;
            return Ok(BlockItem::Plain(Expr::Assign {
                target: name,
                value: Box::new(value),
            }));
        }

        // Indexed assignment stub: `ident[...] = expr` — parse and discard.
        // Real indexed mutation needs an lvalue grammar we don't have yet.
        if matches!(self.peek(), Token::Ident(_))
            && matches!(self.tokens.get(self.pos + 1), Some(Token::LBracket))
        {
            let mut look = self.pos + 2;
            let mut depth: i32 = 1;
            while let Some(t) = self.tokens.get(look) {
                match t {
                    Token::LBracket => depth += 1,
                    Token::RBracket => {
                        depth -= 1;
                        if depth == 0 { break; }
                    }
                    _ => {}
                }
                look += 1;
            }
            if matches!(self.tokens.get(look + 1), Some(Token::Eq)) {
                // Consume `ident [ ... ] =`
                while self.pos <= look + 1 {
                    self.advance();
                }
                let _ = self.parse_expr()?;
                return Ok(BlockItem::Plain(Expr::UnitLit));
            }
        }

        // Otherwise: expression statement.
        Ok(BlockItem::Plain(self.parse_expr()?))
    }

    // ─── expressions ────────────────────────────────────────

    fn parse_expr(&mut self) -> Result<Expr, String> {
        // Stamp the line at which the expression starts so walkers
        // (checker / lift / codegen) can surface it in error
        // messages. Recursive parse_expr calls do the same, so
        // deeply nested expressions have redundant wrappers — the
        // AST's `peel` helper strips them all at use.
        let line = self.current_line();
        let inner = self.parse_expr_inner()?;
        Ok(Expr::Spanned(line, Box::new(inner)))
    }

    fn parse_expr_inner(&mut self) -> Result<Expr, String> {
        // `try` and `await` are parse-and-ignore (transparent) for typing.
        while matches!(self.peek(), Token::Try | Token::Await) {
            self.advance();
        }
        // `throw expr` produces an Expr::Throw with Never type.
        if matches!(self.peek(), Token::Throw) {
            self.advance();
            let inner = self.parse_expr()?;
            return Ok(Expr::Throw(Box::new(inner)));
        }
        if matches!(self.peek(), Token::Match) {
            return self.parse_match();
        }
        if matches!(self.peek(), Token::If) {
            return self.parse_if();
        }
        self.parse_or()
    }

    // Precedence ladder (lowest → highest):
    //   ||, &&, == / !=, + / -, * / /, unary, postfix
    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut e = self.parse_and()?;
        while matches!(self.peek(), Token::PipePipe) {
            self.advance();
            let r = self.parse_and()?;
            e = Expr::BinOp {
                op: BinOp::Or,
                lhs: Box::new(e),
                rhs: Box::new(r),
            };
        }
        Ok(e)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut e = self.parse_eq()?;
        while matches!(self.peek(), Token::AmpAmp) {
            self.advance();
            let r = self.parse_eq()?;
            e = Expr::BinOp {
                op: BinOp::And,
                lhs: Box::new(e),
                rhs: Box::new(r),
            };
        }
        Ok(e)
    }

    fn parse_eq(&mut self) -> Result<Expr, String> {
        let mut e = self.parse_add()?;
        loop {
            let op = match self.peek() {
                Token::EqEq  => BinOp::Eq,
                Token::BangEq => BinOp::Neq,
                Token::Lt    => BinOp::Lt,
                Token::Leq   => BinOp::Leq,
                Token::Gt    => BinOp::Gt,
                Token::Geq   => BinOp::Geq,
                _ => break,
            };
            self.advance();
            let r = self.parse_add()?;
            e = Expr::BinOp {
                op,
                lhs: Box::new(e),
                rhs: Box::new(r),
            };
        }
        Ok(e)
    }

    fn parse_add(&mut self) -> Result<Expr, String> {
        let mut e = self.parse_mul()?;
        while matches!(self.peek(), Token::Plus | Token::Minus) {
            let op = if matches!(self.peek(), Token::Plus) { BinOp::Add } else { BinOp::Sub };
            self.advance();
            let r = self.parse_mul()?;
            e = Expr::BinOp {
                op,
                lhs: Box::new(e),
                rhs: Box::new(r),
            };
        }
        Ok(e)
    }

    fn parse_mul(&mut self) -> Result<Expr, String> {
        let mut e = self.parse_unary()?;
        while matches!(self.peek(), Token::Star | Token::Slash) {
            let op = if matches!(self.peek(), Token::Star) { BinOp::Mul } else { BinOp::Div };
            self.advance();
            let r = self.parse_unary()?;
            e = Expr::BinOp {
                op,
                lhs: Box::new(e),
                rhs: Box::new(r),
            };
        }
        Ok(e)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        if matches!(self.peek(), Token::Bang) {
            self.advance();
            let e = self.parse_unary()?;
            return Ok(Expr::Not(Box::new(e)));
        }
        if matches!(self.peek(), Token::Star) {
            // Prefix `*expr` — dereference an inout reference.
            // No ambiguity with binary `*`: binary is reached only
            // via parse_mul after an atom has already been parsed.
            self.advance();
            let e = self.parse_unary()?;
            return Ok(Expr::Deref(Box::new(e)));
        }
        if matches!(self.peek(), Token::Amp) {
            self.advance();
            let name = if matches!(self.peek(), Token::SelfKw) {
                self.advance();
                "self".to_string()
            } else {
                self.parse_ident()?
            };
            return Ok(Expr::Borrow(name));
        }
        if matches!(self.peek(), Token::Minus) {
            // Prefix `-` desugars to `0 - x`. No separate AST node
            // needed; BinOp::Sub with a zero literal does the work.
            self.advance();
            let e = self.parse_unary()?;
            return Ok(Expr::BinOp {
                op: BinOp::Sub,
                lhs: Box::new(Expr::IntLit(0)),
                rhs: Box::new(e),
            });
        }
        if matches!(self.peek(), Token::Spawn) {
            self.advance();
            let name = self.parse_ident()?;
            // Optional `(args)`. `spawn fn` and `spawn fn()` both work
            // for 0-arg; `spawn fn(x)` passes one arg.
            let args = if matches!(self.peek(), Token::LParen) {
                self.advance();
                let a = self.parse_args()?;
                self.expect(Token::RParen)?;
                a
            } else {
                vec![]
            };
            return Ok(Expr::Spawn(name, args));
        }
        self.parse_postfix()
    }

    /// Atom + postfix chain: `atom ( . ident ( '(' args ')' )? | '(' args ')' )*`.
    /// Field access becomes Expr::Field, method call becomes a desugared Call
    /// with the receiver inserted as the first argument. Trailing-closure
    /// syntax (`f { body }`) is accepted and discarded — closures aren't
    /// modeled yet; the body is parsed for validity and replaced with UnitLit.
    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut e = self.parse_atom()?;
        loop {
            match self.peek() {
                Token::Dot => {
                    self.advance();
                    let name = self.parse_ident()?;
                    if matches!(self.peek(), Token::LParen) {
                        // Reserved-method special cases: `ident.entry(k)` →
                        // Expr::DictEntry, `ident.insert(v)` → Expr::SlotInsert.
                        // These AST nodes otherwise have no source form.
                        // Requires the receiver to be a Var (binding name).
                        if (name == "entry" || name == "insert")
                            && matches!(&e, Expr::Var(_))
                        {
                            let Expr::Var(recv_name) = e.clone() else { unreachable!() };
                            self.advance();
                            let mut args = self.parse_args()?;
                            self.expect(Token::RParen)?;
                            if args.len() != 1 {
                                return Err(format!(
                                    "{}: expected 1 argument, got {}",
                                    name, args.len()));
                            }
                            let arg = args.remove(0);
                            e = if name == "entry" {
                                Expr::DictEntry {
                                    dict: recv_name,
                                    key: Box::new(arg),
                                }
                            } else {
                                Expr::SlotInsert {
                                    slot: recv_name,
                                    value: Box::new(arg),
                                }
                            };
                            continue;
                        }
                        // Method call: desugar `recv.m(args)` → `m(recv, args)`.
                        self.advance();
                        let mut args = self.parse_args()?;
                        self.expect(Token::RParen)?;
                        if self.allow_trailing_closure
                            && matches!(self.peek(), Token::LBrace)
                        {
                            self.skip_closure_body()?;
                            args.push(Expr::UnitLit);
                        }
                        args.insert(0, e);
                        e = Expr::Call { f: name, args };
                    } else if self.allow_trailing_closure
                        && matches!(self.peek(), Token::LBrace) {
                        // `recv.method { body }` trailing closure, no parens.
                        self.skip_closure_body()?;
                        e = Expr::Call { f: name, args: vec![e, Expr::UnitLit] };
                    } else {
                        e = Expr::Field(Box::new(e), name);
                    }
                }
                Token::LParen if matches!(&e, Expr::Var(_)) => {
                    if let Expr::Var(name) = e.clone() {
                        self.advance();
                        e = self.parse_call_or_record(name)?;
                        if self.allow_trailing_closure
                            && matches!(self.peek(), Token::LBrace)
                        {
                            self.skip_closure_body()?;
                            if let Expr::Call { args, .. } = &mut e {
                                args.push(Expr::UnitLit);
                            }
                        }
                    } else {
                        break;
                    }
                }
                // Non-Var callee followed by `(` — first-class fn
                // application (Apply). Covers closures stored in
                // bindings but already unpacked, lambdas called
                // directly, or the result of higher-order fns.
                Token::LParen => {
                    self.advance();
                    let args = self.parse_args()?;
                    self.expect(Token::RParen)?;
                    e = Expr::Apply(Box::new(e), args);
                }
                Token::LBrace if self.allow_trailing_closure
                    && matches!(&e, Expr::Var(_)) =>
                {
                    // `nursery { ... }` — trailing-closure call with no args.
                    if let Expr::Var(name) = e.clone() {
                        self.skip_closure_body()?;
                        e = Expr::Call { f: name, args: vec![Expr::UnitLit] };
                    } else {
                        break;
                    }
                }
                _ => break,
            }
        }
        Ok(e)
    }

    /// Parse a `{ ... }` closure body and discard. Handles an optional
    /// `param (, param)* in` header (Swift-style `{ x in body }`).
    fn skip_closure_body(&mut self) -> Result<(), String> {
        self.expect(Token::LBrace)?;
        // Optional closure-param header: `ident (, ident)* in`.
        // Detect by scanning ahead to see if `in` precedes the first `;` or `}`.
        let mut look = self.pos;
        let mut has_in = false;
        while let Some(t) = self.tokens.get(look) {
            match t {
                Token::In => { has_in = true; break; }
                Token::RBrace | Token::Semi | Token::Eof => break,
                _ => look += 1,
            }
        }
        if has_in {
            while !matches!(self.peek(), Token::In | Token::Eof) {
                self.advance();
            }
            if matches!(self.peek(), Token::In) { self.advance(); }
        }
        // Parse body stmts; discard the result.
        while !matches!(self.peek(), Token::RBrace) {
            let _ = self.parse_stmt()?;
            if matches!(self.peek(), Token::Semi) { self.advance(); }
        }
        self.expect(Token::RBrace)?;
        Ok(())
    }

    /// Decide between record construction (`Name(field: v, ...)`) and
    /// function call (`Name(v, v, ...)`) by peeking at the first argument.
    fn parse_call_or_record(&mut self, name: String) -> Result<Expr, String> {
        // Empty () → function call with no args.
        if matches!(self.peek(), Token::RParen) {
            self.advance();
            return Ok(Expr::Call { f: name, args: vec![] });
        }
        // `ident :` → record construction.
        if matches!(self.peek(), Token::Ident(_))
            && matches!(self.tokens.get(self.pos + 1), Some(Token::Colon))
        {
            let mut fields = Vec::new();
            while !matches!(self.peek(), Token::RParen) {
                let fname = self.parse_ident()?;
                self.expect(Token::Colon)?;
                let v = self.parse_expr()?;
                fields.push((fname, v));
                if matches!(self.peek(), Token::Comma) { self.advance(); }
            }
            self.expect(Token::RParen)?;
            return Ok(Expr::RecordLit { ty: name, fields });
        }
        // Otherwise: regular call.
        let args = self.parse_args()?;
        self.expect(Token::RParen)?;
        Ok(Expr::Call { f: name, args })
    }

    fn parse_args(&mut self) -> Result<Vec<Expr>, String> {
        let mut args = Vec::new();
        while !matches!(self.peek(), Token::RParen) {
            // Named argument: `label: expr` — discard the label; we
            // don't model named args yet.
            if matches!(self.peek(), Token::Ident(_))
                && matches!(self.tokens.get(self.pos + 1), Some(Token::Colon))
            {
                self.advance(); // label
                self.advance(); // :
            }
            args.push(self.parse_expr()?);
            if matches!(self.peek(), Token::Comma) { self.advance(); }
        }
        Ok(args)
    }

    fn parse_atom(&mut self) -> Result<Expr, String> {
        match self.peek() {
            Token::IntLit(_) => {
                if let Token::IntLit(n) = self.advance() { Ok(Expr::IntLit(n)) } else { unreachable!() }
            }
            Token::StringLit(_) => {
                if let Token::StringLit(s) = self.advance() { Ok(Expr::StringLit(s)) } else { unreachable!() }
            }
            Token::True => { self.advance(); Ok(Expr::BoolLit(true)) }
            Token::False => { self.advance(); Ok(Expr::BoolLit(false)) }
            Token::SelfKw => { self.advance(); Ok(Expr::Var("self".to_string())) }
            Token::LParen => {
                self.advance();
                if matches!(self.peek(), Token::RParen) {
                    self.advance();
                    return Ok(Expr::UnitLit);
                }
                let first = self.parse_expr()?;
                // Tuple? `(a, b, ...)`
                if matches!(self.peek(), Token::Comma) {
                    let mut elems = vec![first];
                    while matches!(self.peek(), Token::Comma) {
                        self.advance();
                        if matches!(self.peek(), Token::RParen) { break; }
                        elems.push(self.parse_expr()?);
                    }
                    self.expect(Token::RParen)?;
                    return Ok(Expr::Tuple(elems));
                }
                self.expect(Token::RParen)?;
                Ok(first)
            }
            Token::LBracket => {
                // Array literal `[a, b, c]`
                self.advance();
                let mut elems = Vec::new();
                while !matches!(self.peek(), Token::RBracket) {
                    elems.push(self.parse_expr()?);
                    if matches!(self.peek(), Token::Comma) { self.advance(); }
                }
                self.expect(Token::RBracket)?;
                Ok(Expr::Array(elems))
            }
            Token::LBrace => {
                // Three shapes share `{`: dict literals, lambdas,
                // and blocks. Priority: lambda > dict > block.
                //
                // Lambda:  `{ name: Ty (, name: Ty)* in body }`
                //          detect by `in` appearing before the
                //          matching `}` at brace-depth 0.
                // Dict:    `{ }` (empty) or `{ "key": v, ... }` /
                //          `{ ident: v, ... }`  — detected by the
                //          pre-existing heuristic.
                // Block:   everything else.
                let next = self.tokens.get(self.pos + 1);
                let next2 = self.tokens.get(self.pos + 2);
                if self.looks_like_lambda() {
                    self.advance();  // consume `{`
                    return self.parse_lambda_body();
                }
                let is_empty_dict = matches!(next, Some(Token::RBrace));
                let is_dict_literal = matches!(
                    next,
                    Some(Token::StringLit(_)) | Some(Token::Ident(_))
                ) && matches!(next2, Some(Token::Colon));
                if is_empty_dict || is_dict_literal {
                    self.advance();
                    let mut depth: i32 = 1;
                    while depth > 0 && !matches!(self.peek(), Token::Eof) {
                        match self.peek() {
                            Token::LBrace => depth += 1,
                            Token::RBrace => depth -= 1,
                            _ => {}
                        }
                        self.advance();
                    }
                    Ok(Expr::DictEmpty(Ty::Never, Ty::Never))
                } else {
                    self.parse_block()
                }
            }
            Token::Dot => {
                // Shorthand variant in expression position: `.Variant(args?)`.
                // No contextual type inference yet — emit as Variant with
                // placeholder ty "_". The checker permits this when the
                // surrounding context doesn't enforce a type (e.g. inside
                // `throw`, which is Never anyway).
                self.advance();
                let variant = self.parse_ident()?;
                let args = if matches!(self.peek(), Token::LParen) {
                    self.advance();
                    let a = self.parse_args()?;
                    self.expect(Token::RParen)?;
                    a
                } else {
                    vec![]
                };
                Ok(Expr::Variant { ty: "_".into(), variant, args })
            }
            Token::Ident(_) => {
                let name = self.parse_ident()?;
                if matches!(self.peek(), Token::ColonColon) {
                    self.advance();
                    let second = self.parse_ident()?;
                    // 3-segment path `mod::Type::Variant(args)` —
                    // variant constructor inside an imported
                    // module. After the module namespacing pass in
                    // main.rs renamed `Type` to `mod__Type`, this
                    // is how user code references it at the source
                    // level. Requires module name (first segment)
                    // lowercase and the two name segments upper-
                    // case.
                    if matches!(self.peek(), Token::ColonColon) {
                        self.advance();
                        let third = self.parse_ident()?;
                        let args = if matches!(self.peek(), Token::LParen) {
                            self.advance();
                            let a = self.parse_args()?;
                            self.expect(Token::RParen)?;
                            a
                        } else {
                            vec![]
                        };
                        let first_upper = name.chars().next()
                            .map(|c| c.is_ascii_uppercase())
                            .unwrap_or(false);
                        if first_upper {
                            return Err(format!(
                                "3-segment path `{}::{}::{}`: first segment must be \
                                 a lowercase module name",
                                name, second, third));
                        }
                        return Ok(Expr::Variant {
                            ty: format!("{}__{}", name, second),
                            variant: third,
                            args,
                        });
                    }
                    let args = if matches!(self.peek(), Token::LParen) {
                        self.advance();
                        let a = self.parse_args()?;
                        self.expect(Token::RParen)?;
                        a
                    } else {
                        vec![]
                    };
                    // Disambiguate by case: `Type::Variant(...)` is a
                    // sum-constructor; `module::fn(...)` is a qualified
                    // call into an imported module. Types in Ember are
                    // conventionally upper-case, modules (= filenames)
                    // lower-case, which gives us a purely syntactic
                    // split with no lookup needed.
                    let first_upper = name.chars().next()
                        .map(|c| c.is_ascii_uppercase())
                        .unwrap_or(false);
                    if first_upper {
                        Ok(Expr::Variant { ty: name, variant: second, args })
                    } else {
                        // Rewrite to a Call on the mangled name the
                        // driver produces during merge.
                        Ok(Expr::Call {
                            f: format!("{}__{}", name, second),
                            args,
                        })
                    }
                } else {
                    Ok(Expr::Var(name))
                }
            }
            t => Err(format!("expected expression, got {:?}", t)),
        }
    }

    // ─── lambda ────────────────────────────────────────────

    /// Peek ahead from the current position (which should be at `{`)
    /// to decide whether this is a lambda expression — that is,
    /// whether an `in` appears before the matching `}` at the same
    /// brace depth. Stops at `Semi` or `Eof` as "definitely not a
    /// lambda" signals.
    fn looks_like_lambda(&self) -> bool {
        debug_assert!(matches!(self.tokens.get(self.pos), Some(Token::LBrace)));
        let mut i = self.pos + 1;
        let mut depth: i32 = 1;
        while let Some(t) = self.tokens.get(i) {
            match t {
                Token::LBrace => depth += 1,
                Token::RBrace => {
                    depth -= 1;
                    if depth == 0 { return false; }
                }
                Token::In if depth == 1 => return true,
                Token::Semi | Token::Eof if depth == 1 => return false,
                _ => {}
            }
            i += 1;
        }
        false
    }

    /// Parse the body of a lambda after its opening `{` has been
    /// consumed. Form: `name: Ty (, name: Ty)* in body }`, or
    /// `() in body }` for the zero-param case. The body accepts
    /// the same statement-list grammar as fn/block bodies —
    /// `let`/`var` bindings, assignments, plain expressions.
    fn parse_lambda_body(&mut self) -> Result<Expr, String> {
        let mut params: Vec<(String, Ty)> = Vec::new();
        if matches!(self.peek(), Token::LParen) {
            self.advance();
            self.expect(Token::RParen)?;
        } else {
            while !matches!(self.peek(), Token::In) {
                let name = self.parse_ident()?;
                self.expect(Token::Colon)?;
                let ty = self.parse_type()?;
                params.push((name, ty));
                if matches!(self.peek(), Token::Comma) { self.advance(); }
            }
        }
        self.expect(Token::In)?;
        let items = self.parse_stmt_list()?;
        self.expect(Token::RBrace)?;
        Ok(Expr::Lambda(params, Box::new(build_block(items))))
    }

    fn parse_if(&mut self) -> Result<Expr, String> {
        self.expect(Token::If)?;
        let saved = self.allow_trailing_closure;
        self.allow_trailing_closure = false;
        let cond = self.parse_expr()?;
        self.allow_trailing_closure = saved;
        let then = self.parse_block()?;
        let else_ = if matches!(self.peek(), Token::Else) {
            self.advance();
            if matches!(self.peek(), Token::If) {
                // `else if` — parse as a nested if
                self.parse_if()?
            } else {
                self.parse_block()?
            }
        } else {
            Expr::UnitLit
        };
        Ok(Expr::If {
            cond: Box::new(cond),
            then: Box::new(then),
            else_: Box::new(else_),
        })
    }

    // ─── match ──────────────────────────────────────────────

    fn parse_match(&mut self) -> Result<Expr, String> {
        self.expect(Token::Match)?;
        // Don't let the scrutinee's postfix parser eat `{` as a trailing
        // closure — that `{` belongs to the match body.
        let saved = self.allow_trailing_closure;
        self.allow_trailing_closure = false;
        let scrut = self.parse_expr()?;
        self.allow_trailing_closure = saved;
        self.expect(Token::LBrace)?;
        let mut arms = Vec::new();
        while !matches!(self.peek(), Token::RBrace) {
            let pat = self.parse_pattern()?;
            self.expect(Token::FatArrow)?;
            let body = self.parse_expr()?;
            arms.push(Arm { pat, body });
            // Comma/semi optional between arms. This can cause the arm
            // body's postfix parser to greedily chase `.Variant` into the
            // next arm's pattern in rare cases — add an explicit separator
            // there if that happens.
            if matches!(self.peek(), Token::Comma | Token::Semi) {
                self.advance();
            }
        }
        self.expect(Token::RBrace)?;
        Ok(Expr::Match {
            scrutinee: Box::new(scrut),
            arms,
        })
    }

    fn parse_pattern(&mut self) -> Result<Pattern, String> {
        if matches!(self.peek(), Token::Underscore) {
            self.advance();
            return Ok(Pattern::Wild);
        }
        if matches!(self.peek(), Token::Dot) {
            self.advance();
            let variant = self.parse_ident()?;
            let sub = if matches!(self.peek(), Token::LParen) {
                self.advance();
                let mut sub = Vec::new();
                while !matches!(self.peek(), Token::RParen) {
                    sub.push(self.parse_pattern()?);
                    if matches!(self.peek(), Token::Comma) { self.advance(); }
                }
                self.expect(Token::RParen)?;
                sub
            } else {
                vec![]
            };
            return Ok(Pattern::Variant { variant, sub });
        }
        // Tuple pattern `(p, p, ...)`
        if matches!(self.peek(), Token::LParen) {
            self.advance();
            let mut elems = Vec::new();
            while !matches!(self.peek(), Token::RParen) {
                elems.push(self.parse_pattern()?);
                if matches!(self.peek(), Token::Comma) { self.advance(); }
            }
            self.expect(Token::RParen)?;
            return Ok(Pattern::Tuple(elems));
        }
        // List pattern `[p, p, ...]`
        if matches!(self.peek(), Token::LBracket) {
            self.advance();
            let mut elems = Vec::new();
            while !matches!(self.peek(), Token::RBracket) {
                elems.push(self.parse_pattern()?);
                if matches!(self.peek(), Token::Comma) { self.advance(); }
            }
            self.expect(Token::RBracket)?;
            return Ok(Pattern::List(elems));
        }
        // Literal patterns
        if let Token::IntLit(n) = self.peek() {
            let n = *n;
            self.advance();
            return Ok(Pattern::IntLit(n));
        }
        if let Token::StringLit(_) = self.peek() {
            if let Token::StringLit(s) = self.advance() {
                return Ok(Pattern::StringLit(s));
            }
            unreachable!()
        }
        // Ident: either a variant-like `Name(...)`, a record-like
        // `Name { field: pat, ... }`, or a bare binding.
        let name = self.parse_ident()?;
        if matches!(self.peek(), Token::LParen) {
            self.advance();
            let mut sub = Vec::new();
            while !matches!(self.peek(), Token::RParen) {
                sub.push(self.parse_pattern()?);
                if matches!(self.peek(), Token::Comma) { self.advance(); }
            }
            self.expect(Token::RParen)?;
            return Ok(Pattern::Variant { variant: name, sub });
        }
        if matches!(self.peek(), Token::LBrace) {
            self.advance();
            let mut fields: Vec<(String, Pattern)> = Vec::new();
            while !matches!(self.peek(), Token::RBrace) {
                let field_name = self.parse_ident()?;
                let field_pat = if matches!(self.peek(), Token::Colon) {
                    self.advance();
                    self.parse_pattern()?
                } else {
                    // Shorthand: `{ x, y }` → bind each field to a
                    // local of the same name. Equivalent to
                    // `{ x: x, y: y }`.
                    Pattern::Bind(field_name.clone())
                };
                fields.push((field_name, field_pat));
                if matches!(self.peek(), Token::Comma) { self.advance(); }
            }
            self.expect(Token::RBrace)?;
            return Ok(Pattern::Record { ty: name, fields });
        }
        Ok(Pattern::Bind(name))
    }
}

// ─── block folding ──────────────────────────────────────

enum BlockItem {
    Bind { mutable: bool, name: String, ann: Option<Ty>, value: Expr },
    Plain(Expr),
}

fn build_block(items: Vec<BlockItem>) -> Expr {
    if items.is_empty() {
        return Expr::UnitLit;
    }
    let mut iter = items.into_iter();
    let first = iter.next().unwrap();
    match first {
        BlockItem::Bind { mutable, name, ann, value } => {
            let body = build_block(iter.collect());
            Expr::Let {
                mutable,
                name,
                ann,
                value: Box::new(value),
                body: Box::new(body),
            }
        }
        BlockItem::Plain(e) => {
            let rest: Vec<BlockItem> = iter.collect();
            if rest.is_empty() {
                e
            } else {
                match build_block(rest) {
                    Expr::Seq(mut xs) => {
                        xs.insert(0, e);
                        Expr::Seq(xs)
                    }
                    other => Expr::Seq(vec![e, other]),
                }
            }
        }
    }
}
