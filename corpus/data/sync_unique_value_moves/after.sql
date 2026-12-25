-- Division by zero when the rows are not as expected.
SELECT 1 / (CASE WHEN (SELECT string_agg(code || '=' || label, ',' ORDER BY code) FROM plans) = 'a=Old,b=Pro,d=Basic' THEN 1 ELSE 0 END);
