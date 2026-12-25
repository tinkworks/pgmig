-- Division by zero when the rows are not as expected.
SELECT 1 / (CASE WHEN (SELECT string_agg(id || code || name || coalesce(note, '-'), ',' ORDER BY id) FROM roles) = '1adminAdministratorkept,3userUser-' THEN 1 ELSE 0 END);
