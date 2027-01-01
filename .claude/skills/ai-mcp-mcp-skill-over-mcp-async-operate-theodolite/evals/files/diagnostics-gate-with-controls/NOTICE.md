# Starter fixture
Two Rust files for a theodolite diagnostics gate: with-error.rs carries a deliberate E0308 type mismatch (the positive control); clean.rs is the known-clean control. A verified gate reports the first and reads zero on the second, in the same session.
