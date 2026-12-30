`qcvm` is version 0.7.0 from crates.io with one change, in `src/progs/mod.rs`: the check that a
`VmScalar` takes 24 bytes is only made where pointers have 64 bits. On the web they have 32, so the
crate doesn't compile there otherwise. It can go once a release has that change.
