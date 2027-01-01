# Working with code
Read the nearest project guide and check the working tree for existing changes.
Find the owning module, then trace its callers and tests.
Reproduce the reported behavior and fix its root cause.
Follow local conventions. Keep public contracts stable unless asked, and update every affected caller.
Run the narrow check first, then the real entry point with its failure cases, then broader checks for shared behavior.
Keep generated outputs in step with their sources. Inspect the final diff for stray files.
Flag migration or compatibility concerns.
Distinguish a local edit from a published change.
