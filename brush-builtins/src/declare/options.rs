//! What the options of a command that makes declarations ask of the variable of a list, which the shell
//! assigns before the builtin runs.

use brush_core::{
    builtins::OperandRole,
    declarations::{Declaration, DeclarationScope},
};

/// The role of the operands of builtins that declare variables in a function's scope.
pub(crate) const LOCAL_DECLARATIONS: OperandRole =
    OperandRole::Declarations(|words| read_options(DeclarationScope::Local, words));

/// The role of the operands of builtins that declare the variables that are visible.
pub(crate) const VISIBLE_DECLARATIONS: OperandRole =
    OperandRole::Declarations(|words| read_options(DeclarationScope::Visible, words));

/// Reads the options among the words before a list. As in bash, that's done the same way for all of
/// these builtins, whether or not they have the option: they refuse it only once they run.
///
/// # Arguments
///
/// * `scope` - The scope in which the builtin declares variables.
/// * `words` - The words, as they're written.
fn read_options(scope: DeclarationScope, words: &[&str]) -> Declaration {
    let mut declaration = Declaration {
        scope,
        ..Declaration::default()
    };
    let changes = &mut declaration.changes;
    let mut has_operand = false;
    for word in words {
        let (value, letters) = match (word.strip_prefix('-'), word.strip_prefix('+')) {
            (Some(letters), _) => (true, letters),
            (_, Some(letters)) => (false, letters),
            _ => {
                has_operand = true;
                continue;
            }
        };
        for letter in letters.chars() {
            // As in bash, these count even after an operand.
            match (letter, value) {
                ('a', true) => changes.indexed_array = Some(true),
                ('A', true) => changes.associative_array = Some(true),
                ('I', true) => declaration.inherit = true,
                ('g', true) if scope == DeclarationScope::Local => {
                    declaration.scope = DeclarationScope::Global;
                }
                _ => (),
            }
            let change = match letter {
                'c' => &mut changes.capitalize,
                'i' => &mut changes.integer,
                'l' => &mut changes.lowercase,
                't' => &mut changes.traced,
                'u' => &mut changes.uppercase,
                _ => continue,
            };
            // `+i` wins over `-i`.
            if !has_operand && *change != Some(false) {
                *change = Some(value);
            }
        }
    }
    declaration
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_before_a_list_are_read() {
        let read = |words: &[&str]| read_options(DeclarationScope::Local, words);

        let declaration = read(&["-Ag", "-Ii", "+u"]);
        assert_eq!(declaration.scope, DeclarationScope::Global);
        assert!(declaration.inherit);
        assert_eq!(declaration.changes.associative_array, Some(true));
        assert_eq!(declaration.changes.integer, Some(true));
        assert_eq!(declaration.changes.uppercase, Some(false));

        // Only some count after an operand.
        let changes = read(&["x", "-ai"]).changes;
        assert_eq!(changes.indexed_array, Some(true));
        assert_eq!(changes.integer, None);

        // `+` wins in either order.
        assert_eq!(read(&["-i", "+i"]).changes.integer, Some(false));
        assert_eq!(read(&["+i", "-i"]).changes.integer, Some(false));
    }

    #[test]
    fn a_global_scope_is_only_for_builtins_that_declare_locals() {
        let declaration = read_options(DeclarationScope::Visible, &["-g"]);
        assert_eq!(declaration.scope, DeclarationScope::Visible);
    }
}
