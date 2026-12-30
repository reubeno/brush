//! Lists that are assigned to arrays, as in `a=(x "$y" [3]=z)`.
//!
//! The words of a list come from a script, or from text that a declaration builtin is given; either
//! way, they're read the same. How depends on the kind of array:
//!
//! * For an associative array, the shell finds an element's key in the word as it's written.
//! * For an indexed array, it expands the word first, and finds the key in what results. So the value
//!   of `$k` in `[$k]=x` can move the end of the subscript. The subscript is then expanded once more,
//!   except with the `assoc_expand_once` option.

use std::io::Write;

use brush_parser::{ast, word};

use crate::{
    ErrorKind, ExecutionParameters, Shell, ShellVariable,
    env::AssignmentOptions,
    error, escape, expansion, extensions,
    references::Subscript,
    variables::{ArrayKind, ArrayLiteral, Key, ShellValue, ShellValueLiteral},
};

/// An element of a list whose word has been expanded.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Element {
    /// A value without a key. A word can become any number of them.
    Value(String),
    /// `[subscript]=value`, or `[subscript]+=value` to append.
    Keyed {
        subscript: String,
        append: bool,
        value: String,
    },
    /// Text from a word that starts with a bracket, but in which no key was found.
    Unkeyed(String),
}

/// The elements of a list that's written in a declaration, expanded.
pub(crate) struct DeclaredList(Vec<Element>);

/// Assigns a list that's written in a script to a variable.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The execution parameters to expand with.
/// * `name` - The name of the variable.
/// * `words` - The words of the list, as they're written.
/// * `options` - Whether to append, and where to look for the variable.
pub(crate) async fn assign_words(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    name: &str,
    words: &[ast::Word],
    options: AssignmentOptions,
) -> Result<(), error::Error> {
    let target = Target { name, options };
    let var = target.variable(shell);
    if var.is_some_and(ShellVariable::is_readonly) {
        return Err(error::Error::from(ErrorKind::ReadonlyVariable).for_variable(name));
    }
    if !var.is_some_and(|var| var.value().is_associative_array()) {
        let elements = expand_words(shell, params, words).await?;
        let expands_subscripts = !shell.options().array_expand_once;
        return target
            .assign_indexed(shell, params, elements, expands_subscripts)
            .await;
    }

    let is_paired = is_paired(words);
    let mut list = AssociativeList::new(target, params, is_paired);
    for (i, word) in words.iter().enumerate() {
        let paired_as = is_paired.then_some(if i % 2 == 0 {
            expansion::WordKind::Scalar
        } else {
            expansion::WordKind::AssignmentValue
        });
        let element = expand_associative_word(shell, params, word, paired_as).await?;
        list.push(shell, element)?;
    }
    list.finish(shell)
}

/// Assigns a list that's given as text, such as `(a "$b" [k]=c)`, as if it were written in a script.
/// The one difference is that a bad element only ends the list, with a message.
///
/// It's an [`ErrorKind::InvalidArrayLiteral`] if the text isn't a list.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The execution parameters to expand with.
/// * `name` - The name of the variable.
/// * `text` - The text, including its parentheses.
/// * `options` - Whether to append, and where to look for the variable.
pub async fn assign_text(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    name: &str,
    text: &str,
    options: AssignmentOptions,
) -> Result<(), error::Error> {
    let words = word::parse_list(text, &shell.parser_options())
        .map_err(|_| ErrorKind::InvalidArrayLiteral(text.to_owned()))?;
    match assign_words(shell, params, name, &words, options).await {
        Err(err) if matches!(err.kind(), ErrorKind::BadArraySubscript(_)) => {
            writeln!(params.stderr(shell), "{err}")?;
            Ok(())
        }
        result => result,
    }
}

impl DeclaredList {
    /// Expands the words of a list that's written in a declaration.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `params` - The execution parameters to expand with.
    /// * `words` - The words of the list, as they're written.
    /// * `kind` - The kind of array that the declaration's options ask for. The words are read for
    ///   that, and not for the kind that the variable turns out to have.
    pub(crate) async fn expand(
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
        words: &[ast::Word],
        kind: Option<ArrayKind>,
    ) -> Result<Self, error::Error> {
        if kind != Some(ArrayKind::Associative) {
            let mut elements = expand_words(shell, params, words).await?;
            // An element whose subscript doesn't even end is a value like any other.
            let options = shell.parser_options();
            for element in &mut elements {
                if let Element::Unkeyed(text) = element
                    && word::split_subscript(text, &options).is_none()
                {
                    *element = Element::Value(std::mem::take(text));
                }
            }
            return Ok(Self(elements));
        }
        let is_paired = is_paired(words);
        let mut elements = Vec::with_capacity(words.len());
        for word in words {
            // As in bash, a value of a pair isn't one of an assignment here: a tilde after a colon
            // isn't expanded.
            let paired_as = is_paired.then_some(expansion::WordKind::Scalar);
            let element = expand_associative_word(shell, params, word, paired_as).await?;
            elements.push(element.or_value());
        }
        Ok(Self(elements))
    }

    /// Assigns the elements to the variable that's declared.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `params` - The execution parameters to expand with.
    /// * `name` - The name of the variable.
    /// * `options` - Whether to append, and where to look for the variable.
    pub(crate) async fn assign(
        self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
        name: &str,
        options: AssignmentOptions,
    ) -> Result<(), error::Error> {
        let target = Target { name, options };
        if target.is_associative(shell) {
            let is_paired = matches!(self.0.first(), Some(Element::Value(_)));
            let mut list = AssociativeList::new(target, params, is_paired);
            for element in self.0 {
                list.push(shell, element)?;
            }
            return list.finish(shell);
        }
        // As in bash, a function's declarations don't mind the option.
        let expands_subscripts = !shell.options().array_expand_once || shell.in_function();
        let elements = self.0.into_iter().map(Element::or_value).collect();
        target
            .assign_indexed(shell, params, elements, expands_subscripts)
            .await
    }
}

impl std::fmt::Display for DeclaredList {
    /// Writes the list as the shell traces it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let quote = |text: &str| escape::force_quote(text, escape::QuoteMode::SingleQuote);
        f.write_str("(")?;
        for (i, element) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(" ")?;
            }
            match element {
                Element::Value(value) | Element::Unkeyed(value) => f.write_str(&quote(value))?,
                Element::Keyed {
                    subscript,
                    append,
                    value,
                } => {
                    let op = if *append { "+=" } else { "=" };
                    write!(f, "[{}]{op}{}", quote(subscript), quote(value))?;
                }
            }
        }
        f.write_str(")")
    }
}

/// Where a list goes.
struct Target<'a> {
    name: &'a str,
    options: AssignmentOptions,
}

impl Target<'_> {
    fn variable<'s>(
        &self,
        shell: &'s Shell<impl extensions::ShellExtensions>,
    ) -> Option<&'s ShellVariable> {
        shell
            .env()
            .get_using_policy(self.name, self.options.lookup_policy)
    }

    /// Returns whether the variable is an associative array.
    fn is_associative(&self, shell: &Shell<impl extensions::ShellExtensions>) -> bool {
        self.variable(shell)
            .is_some_and(|var| var.value().is_associative_array())
    }

    /// Assigns a list without elements.
    fn assign_nothing(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
    ) -> Result<(), error::Error> {
        let nothing = ShellValueLiteral::Array(ArrayLiteral::new(vec![]));
        shell.assign_env_var(self.name, None, nothing, self.options)
    }

    /// Stores elements in an indexed array, or in a variable that becomes one.
    async fn assign_indexed(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
        elements: Vec<Element>,
        expands_subscripts: bool,
    ) -> Result<(), error::Error> {
        let lookup = self.options.lookup_policy;
        let var = shell.env_mut().get_mut_using_policy(self.name, lookup);
        // As in bash, a dynamic variable keeps its value, and the subscripts aren't evaluated.
        if let Some(var) = &var
            && matches!(var.value(), ShellValue::Dynamic { .. })
        {
            return Ok(());
        }

        // The value of an integer is evaluated when its element's turn comes.
        let is_integer = var.as_ref().is_some_and(|var| var.is_treated_as_integer());
        let has_only_values = elements.iter().all(|e| matches!(e, Element::Value(_)));
        if has_only_values && (!is_integer || elements.is_empty()) {
            let elements = elements.into_iter().map(|e| (None, e.into_text()));
            let list = ShellValueLiteral::Array(ArrayLiteral::new(elements.collect()));
            return shell.assign_env_var(self.name, None, list, self.options);
        }

        // Clear the array, or make the variable one. As in bash, one that's unset stays that way
        // until it gets an element.
        let mut next_index = if let Some(var) = var {
            if matches!(var.value(), ShellValue::Unset(_)) {
                var.convert_to_array_kind(ArrayKind::Indexed)?;
            } else {
                let nothing = ShellValueLiteral::Array(ArrayLiteral::new(vec![]));
                var.assign(nothing, self.options.append)
                    .map_err(|err| err.for_variable(self.name))?;
            }
            var.next_index()
        } else {
            self.assign_nothing(shell)?;
            Some(0)
        };
        for element in elements {
            let is_unkeyed = matches!(element, Element::Unkeyed(_));
            let mut options = AssignmentOptions {
                append: false,
                ..self.options
            };
            let (key, value) = match element {
                Element::Keyed {
                    subscript,
                    append,
                    value,
                } => {
                    options.append = append;
                    let subscript = if expands_subscripts {
                        Subscript::Source(subscript)
                    } else {
                        Subscript::Final(subscript)
                    };
                    let Some(key) = subscript.index(shell, params, self.name, lookup).await? else {
                        // As in bash, the array isn't unset any more then.
                        if self
                            .variable(shell)
                            .is_some_and(|var| !var.value().is_set())
                        {
                            self.assign_nothing(shell)?;
                        }
                        let subscript = subscript.into_text();
                        let element = Element::Keyed {
                            subscript,
                            append,
                            value,
                        };
                        return Err(ErrorKind::BadArraySubscript(element.into_text()).into());
                    };
                    (key, value)
                }
                Element::Value(value) | Element::Unkeyed(value) => {
                    // The largest index possible has none after it.
                    let index = next_index.ok_or_else(|| {
                        let index = i64::MAX.unsigned_abs().wrapping_add(1);
                        ErrorKind::ArrayIndexOutOfRange(index.to_string())
                    })?;
                    (Key::Index(index.unsigned_abs()), value)
                }
            };
            if let Key::Index(index) = key {
                next_index = i64::try_from(index).ok().and_then(|i| i.checked_add(1));
            }
            // As in bash, such an element of a list that's appended starts with a copy of the first
            // element of the array.
            if is_unkeyed && self.options.append {
                let first = self.variable(shell).map(ShellVariable::value);
                let first = first.and_then(|value| value.get_at(&Key::Index(0), shell));
                if let Some(first) = first.map(std::borrow::Cow::into_owned) {
                    let first = ShellValueLiteral::Scalar(first);
                    shell.assign_env_var(self.name, Some(key.clone()), first, options)?;
                    options.append = true;
                }
            }
            shell.assign_env_var(
                self.name,
                Some(key),
                ShellValueLiteral::Scalar(value),
                options,
            )?;
        }
        Ok(())
    }
}

/// Stores elements in an associative array, one by one. If the first is a value, all are taken for
/// texts that are keys and values in turn. Otherwise, all must have keys.
struct AssociativeList<'a> {
    target: Target<'a>,
    params: &'a ExecutionParameters,
    /// Whether the texts are keys and values in turn.
    is_paired: bool,
    /// The key whose value is next.
    key: Option<String>,
    /// The elements so far, unless they're added to the array.
    elements: Vec<(Option<Key>, String)>,
}

impl<'a> AssociativeList<'a> {
    const fn new(target: Target<'a>, params: &'a ExecutionParameters, is_paired: bool) -> Self {
        Self {
            target,
            params,
            is_paired,
            key: None,
            elements: vec![],
        }
    }

    /// Adds an element. If it's bad, those before it are assigned.
    fn push(
        &mut self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        element: Element,
    ) -> Result<(), error::Error> {
        if self.is_paired {
            let text = element.into_text();
            if let Some(key) = self.key.take() {
                return self.store(shell, key, text, false);
            }
            self.key = Some(text);
            return Ok(());
        }
        match element {
            Element::Keyed {
                subscript,
                append,
                value,
            } if !subscript.is_empty() => self.store(shell, subscript, value, append),
            element => {
                self.replace(shell)?;
                Err(ErrorKind::BadArraySubscript(element.into_text()).into())
            }
        }
    }

    /// Ends the list.
    fn finish(
        mut self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
    ) -> Result<(), error::Error> {
        if let Some(key) = self.key.take() {
            self.store(shell, key, String::new(), false)?;
        }
        self.replace(shell)
    }

    fn store(
        &mut self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        key: String,
        value: String,
        append: bool,
    ) -> Result<(), error::Error> {
        let Target { name, options } = self.target;
        if key.is_empty() {
            // Only one of a pair gets here, and that doesn't end the list.
            let err = error::Error::from(ErrorKind::BadArraySubscript("\"\"".to_owned()));
            writeln!(self.params.stderr(shell), "{err}")?;
            return Ok(());
        }
        let key = Key::Text(key);
        if options.append {
            let options = AssignmentOptions { append, ..options };
            return shell.assign_env_var(
                name,
                Some(key),
                ShellValueLiteral::Scalar(value),
                options,
            );
        }

        // The present array stays visible until the list ends, and `+=` appends to its values.
        let value = shell.evaluate_for_variable(name, options.lookup_policy, value)?;
        let value = match self.target.variable(shell).filter(|_| append) {
            Some(var) => match var.value().get_at(&key, shell) {
                Some(old) => var.convert_value(Some(&old), value),
                None => value,
            },
            None => value,
        };
        self.elements.push((Some(key), value));
        Ok(())
    }

    fn replace(
        &mut self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
    ) -> Result<(), error::Error> {
        let Target { name, options } = self.target;
        let elements = std::mem::take(&mut self.elements);
        let list = ShellValueLiteral::Array(ArrayLiteral::new(elements));
        shell.assign_env_var(name, None, list, options)
    }
}

impl Element {
    /// Takes an element in which no key was found for a value like any other.
    fn or_value(self) -> Self {
        match self {
            Self::Unkeyed(text) => Self::Value(text),
            element => element,
        }
    }

    /// Returns the text of the element's word, expanded.
    fn into_text(self) -> String {
        match self {
            Self::Value(text) | Self::Unkeyed(text) => text,
            Self::Keyed {
                subscript,
                append,
                value,
            } => {
                let op = if append { "+=" } else { "=" };
                std::format!("[{subscript}]{op}{value}")
            }
        }
    }
}

/// Splits a word or text that reads `[subscript]=value` into the subscript, whether it's `+=`, and
/// the value.
fn split_element<'a>(
    shell: &Shell<impl extensions::ShellExtensions>,
    text: &'a str,
) -> Option<(&'a str, bool, &'a str)> {
    if !text.starts_with('[') {
        return None;
    }
    let (subscript, rest) = word::split_subscript(text, &shell.parser_options())?;
    match rest.strip_prefix("+=") {
        Some(value) => Some((subscript, true, value)),
        None => Some((subscript, false, rest.strip_prefix('=')?)),
    }
}

/// Expands the words of a list for an indexed array.
async fn expand_words(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    words: &[ast::Word],
) -> Result<Vec<Element>, error::Error> {
    let mut elements = Vec::with_capacity(words.len());
    for word in words {
        let Some((subscript, append, value)) = split_element(shell, &word.value) else {
            let fields = expansion::full_expand_and_split_word(shell, params, word).await?;
            elements.extend(fields.into_iter().map(Element::Value));
            continue;
        };

        // The value is expanded with the tildes of an assignment. (Not in POSIX mode.)
        let kind = if shell.options().posix_mode {
            expansion::WordKind::ArithmeticExpression
        } else {
            expansion::WordKind::AssignmentValue
        };
        if !expansion::may_expand(subscript) {
            let value = expand_as(shell, params, value, kind).await?;
            elements.push(Element::Keyed {
                subscript: subscript.to_owned(),
                append,
                value,
            });
            continue;
        }

        // No tilde is expanded in a subscript here.
        let arithmetic = expansion::WordKind::ArithmeticExpression;
        let expanded = expand_as(shell, params, subscript, arithmetic).await?;
        let value = expand_as(shell, params, value, kind).await?;
        if !expanded.contains(['[', ']', '\\', '\'', '"', '$', '`']) {
            elements.push(Element::Keyed {
                subscript: expanded,
                append,
                value,
            });
            continue;
        }

        // What it expanded to can move the end of the subscript, so find that again.
        let text = Element::Keyed {
            subscript: expanded,
            append,
            value,
        }
        .into_text();
        elements.push(match split_element(shell, &text) {
            Some((subscript, append, value)) => Element::Keyed {
                subscript: subscript.to_owned(),
                append,
                value: value.to_owned(),
            },
            None => Element::Unkeyed(text),
        });
    }
    Ok(elements)
}

/// Returns whether the words of a list for an associative array are keys and values in turn.
fn is_paired(words: &[ast::Word]) -> bool {
    words
        .first()
        .is_some_and(|word| !word.value.starts_with('['))
}

/// Expands a word of a list for an associative array.
///
/// # Arguments
///
/// * `word` - The word, as it's written.
/// * `paired_as` - What kind of word it is, if the words are keys and values in turn.
async fn expand_associative_word(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    word: &ast::Word,
    paired_as: Option<expansion::WordKind>,
) -> Result<Element, error::Error> {
    if let Some(kind) = paired_as {
        let text = expand_as(shell, params, &word.value, kind).await?;
        return Ok(Element::Value(text));
    }
    let Some((subscript, append, value)) = split_element(shell, &word.value) else {
        return Ok(Element::Unkeyed(word.value.clone()));
    };
    let subscript = expand_as(shell, params, subscript, expansion::WordKind::Scalar).await?;
    let value = expand_as(shell, params, value, expansion::WordKind::AssignmentValue).await?;
    Ok(Element::Keyed {
        subscript,
        append,
        value,
    })
}

/// Expands a word to a single text.
async fn expand_as(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    word: &str,
    kind: expansion::WordKind,
) -> Result<String, error::Error> {
    if !expansion::may_expand(word) {
        return Ok(word.to_owned());
    }
    let options = expansion::ExpanderOptions {
        kind,
        ..Default::default()
    };
    expansion::basic_expand_word_with_options(shell, params, word, &options).await
}
