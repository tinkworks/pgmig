-- City 1 moved to a new region before its old one was deleted, so the cascade did not take it.
-- Division by zero when the rows are not as expected.
SELECT 1 / (CASE WHEN (SELECT string_agg(id || '=' || region, ',' ORDER BY id) FROM cities) = '1=new,3=same,4=new' THEN 1 ELSE 0 END);
