-- Division by zero when the rows are not as expected.
SELECT 1 / (CASE WHEN (SELECT string_agg(code || '=' || name, ',' ORDER BY code) FROM countries) = 'AT=Austria,DE=Deutschland,FR=France,IT=Italy,YU=Yugoslavia' THEN 1 ELSE 0 END);
