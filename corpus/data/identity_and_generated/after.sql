-- Division by zero when the rows are not as expected.
SELECT 1 / (CASE WHEN (SELECT sum(mm) FROM sizes) = 50 THEN 1 ELSE 0 END);
