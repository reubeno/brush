//! Help for builtins that assign to a variable that's named in an operand.

use brush_core::{
    CommandArg, Shell, ShellExtensions,
    references::{InvalidReference, Reference, ReferenceSyntax},
};

/// Reads the reference to a variable that an operand is.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `operand` - The operand.
/// * `written` - The arguments of the command that were written as references. The operand is text
///   like any other if it's not among them.
pub(crate) fn read(
    shell: &Shell<impl ShellExtensions>,
    operand: &str,
    written: &[CommandArg],
) -> Result<Reference, InvalidReference> {
    match written.iter().find(|arg| arg.text() == operand) {
        Some(operand) => Reference::read(shell, operand, ReferenceSyntax::Assign),
        None => Reference::read(shell, &operand.into(), ReferenceSyntax::Assign),
    }
}
