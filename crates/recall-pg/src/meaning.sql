-- SPDX-License-Identifier: AGPL-3.0-only
SELECT seq,ref,(1-(embedding OPERATOR(@vector@.<=>) $8::real[]::@vector@.vector))::real AS score
FROM visible WHERE embedding IS NOT NULL
ORDER BY embedding OPERATOR(@vector@.<=>) $8::real[]::@vector@.vector,seq,ref
LIMIT $7
