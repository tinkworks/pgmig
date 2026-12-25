-- Division by zero when the rows are not as expected.
SELECT 1 / (CASE WHEN (SELECT string_agg(code || '=' || sort || label, ',' ORDER BY code) FROM statuses) = 'cancelled=3Cancelled,open=1Open' THEN 1 ELSE 0 END);
