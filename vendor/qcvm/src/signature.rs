//! The parameters that a builtin takes, see [`Signature`].

use crate::Type;

/// The parameters of a builtin: the ones it requires, the ones it can do without, and the type of
/// any further arguments if it is variadic. This gives the range of argument counts it accepts,
/// [`Signature::min_args`]`..=`[`Signature::max_args`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Signature {
    /// Fixed parameters: the first `required` must be passed, the rest are optional.
    pub params: Vec<Type>,
    /// How many of `params` must be passed.
    pub required: usize,
    /// The type of any arguments after `params`, for variadic builtins.
    pub rest: Option<Type>,
}

impl Signature {
    /// A signature whose parameters are all required.
    pub fn fixed(params: impl IntoIterator<Item = Type>) -> Self {
        let params = params.into_iter().collect::<Vec<_>>();
        Self {
            required: params.len(),
            params,
            rest: None,
        }
    }

    /// Adds optional parameters after the existing ones.
    pub fn with_optional(mut self, optional: impl IntoIterator<Item = Type>) -> Self {
        self.params.extend(optional);
        self
    }

    /// Makes the builtin variadic, taking any number of arguments of type `ty` after its fixed
    /// parameters.
    pub fn with_rest(mut self, ty: Type) -> Self {
        self.rest = Some(ty);
        self
    }

    /// The fewest arguments that a call must pass.
    pub fn min_args(&self) -> usize {
        self.required
    }

    /// The most arguments that a call can pass, or `None` if the builtin is variadic.
    pub fn max_args(&self) -> Option<usize> {
        match self.rest {
            Some(_) => None,
            None => Some(self.params.len()),
        }
    }

    /// The declared type of argument `index`, if any.
    pub fn arg_type(&self, index: usize) -> Option<Type> {
        self.params.get(index).copied().or(self.rest)
    }

    /// How many arguments a call that passes `num_args` arguments has types for: the arguments
    /// past [`Signature::max_args`] aren't read.
    pub(crate) fn num_typed_args(&self, num_args: usize) -> usize {
        match self.max_args() {
            Some(max) => num_args.min(max),
            None => num_args,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_bounds_fixed() {
        let sig = Signature::fixed([Type::Float, Type::Float]);
        assert_eq!((sig.min_args(), sig.max_args()), (2, Some(2)));
        assert_eq!(sig.arg_type(1), Some(Type::Float));
        assert_eq!(sig.arg_type(2), None);
    }

    #[test]
    fn signature_bounds_optional() {
        let sig = Signature::fixed([Type::Float, Type::Float]).with_optional([Type::Entity]);
        assert_eq!((sig.min_args(), sig.max_args()), (2, Some(3)));
        assert_eq!(sig.arg_type(2), Some(Type::Entity));
        assert_eq!(sig.arg_type(3), None);
    }

    #[test]
    fn signature_bounds_rest() {
        let sig = Signature::fixed([Type::Float, Type::Float]).with_rest(Type::AnyScalar);
        assert_eq!((sig.min_args(), sig.max_args()), (2, None));
        assert_eq!(sig.arg_type(1), Some(Type::Float));
        assert_eq!(sig.arg_type(40), Some(Type::AnyScalar));

        // Optional parameters come before the rest.
        let sig = sig.with_optional([Type::Entity]);
        assert_eq!((sig.min_args(), sig.max_args()), (2, None));
        assert_eq!(sig.arg_type(2), Some(Type::Entity));
        assert_eq!(sig.arg_type(3), Some(Type::AnyScalar));
    }
}
