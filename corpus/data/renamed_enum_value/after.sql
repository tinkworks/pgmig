-- Division by zero when the rows are not as expected.
SELECT 1 / (CASE WHEN (SELECT string_agg(m || '=' || label, ',' ORDER BY m) FROM moods) = 'so so=So so,bad=Bad' THEN 1 ELSE 0 END);
