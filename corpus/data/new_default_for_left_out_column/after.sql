-- Division by zero when the rows are not as expected.
SELECT 1 / (CASE WHEN (SELECT string_agg(code || '=' || coalesce(ref, '-'), ',' ORDER BY code) FROM t) = 'a=kept,b=made' THEN 1 ELSE 0 END);
