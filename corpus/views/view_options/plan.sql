ALTER VIEW public.v SET (security_barrier=true, check_option=cascaded);
ALTER VIEW public.w RESET (security_barrier, security_invoker, check_option);
