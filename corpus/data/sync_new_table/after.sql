-- Division by zero when the rows are not as expected.
SELECT 1 / (CASE WHEN (SELECT count(*) FROM levels) = 3 THEN 1 ELSE 0 END);
