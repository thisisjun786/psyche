# Working with code
Read the nearest project guide.
Locate the owning module.
Trace the caller and its tests.
Inspect the working tree for existing changes.
Keep unrelated edits intact.

## Diagnosis
Reproduce the reported behavior.
Check inputs at the first failing boundary.
Separate the root cause from later symptoms.
Record a small failing example when practical.

## Changes
Follow the local language and library conventions.
Keep the public contract stable unless a change is requested.
Update every affected caller together.
Keep state and validation with their owner.
Avoid unrelated formatting or dependency changes.
Handle errors where the caller can act on them.

## Verification
Run the narrow check first.
Check that the earlier failure is gone.
Exercise the real entry point.
Cover missing input and a denied operation where relevant.
Run broader checks for shared behavior.
Inspect the final diff for stray files.
Keep generated outputs consistent with their sources.

## Handoff
Explain the behavior the user can now observe.
Name the checks that passed and those still blocked.
Flag migration or compatibility concerns.
Distinguish a local edit from a published change.
