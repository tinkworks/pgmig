-- Division by zero when the rows are not as expected.
SELECT 1 / (CASE WHEN (SELECT string_agg(id || code, ',' ORDER BY code) FROM t) = '1a,2b' THEN 1 ELSE 0 END);
