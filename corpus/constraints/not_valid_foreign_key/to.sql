CREATE TABLE p (id int PRIMARY KEY);
CREATE TABLE c (id int, pid int, CONSTRAINT c_pid_fkey FOREIGN KEY (pid) REFERENCES p (id));
