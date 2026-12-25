-- Division by zero when the rows, or what the materialized view read, are not as expected.
SELECT 1 / (CASE WHEN (SELECT string_agg(code || '=' || seats, ',' ORDER BY code) FROM plans) = 'big=50,free=1,team=3000000000' THEN 1 ELSE 0 END);
