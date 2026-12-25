-- Division by zero when the rows are not as expected.
SELECT 1 / (CASE WHEN (SELECT string_agg(id || '=' || label, ',' ORDER BY id) FROM codes) = '1=one,2=two' THEN 1 ELSE 0 END);
