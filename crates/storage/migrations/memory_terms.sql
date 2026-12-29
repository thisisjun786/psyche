-- SPDX-License-Identifier: AGPL-3.0-only
-- Keep the indexed text and the query on the same bounded parser path.
-- Split long runs and punctuation before full-text parsing to avoid quadratic work.
regexp_replace(translate(left(@text@,65536),
    $$!"#$%&'()*+,-./:;<=>?@[\]^_`{|}~$$,repeat(' ',32)),'(\S{255})','\1 ','g')
