-- TsuuShare — esquema já aplicado no projeto Supabase (migrations tsuushare_rooms + tsuushare_realtime_safe_topic).
-- Guardado aqui só como referência / para recriar em outro projeto.

create extension if not exists pgcrypto with schema extensions;

create table public.share_rooms (
  id uuid primary key default gen_random_uuid(),
  name text not null check (char_length(name) between 1 and 64),
  owner_id uuid not null references auth.users(id) on delete cascade default auth.uid(),
  invite_token text not null unique,
  created_at timestamptz not null default now()
);

create table public.share_room_members (
  room_id uuid not null references public.share_rooms(id) on delete cascade,
  user_id uuid not null references auth.users(id) on delete cascade,
  display_name text,
  avatar_url text,
  joined_at timestamptz not null default now(),
  primary key (room_id, user_id)
);
create index share_room_members_user_idx on public.share_room_members(user_id);
create index share_rooms_owner_idx on public.share_rooms(owner_id);

alter table public.share_rooms enable row level security;
alter table public.share_room_members enable row level security;

create or replace function public.share_is_member(p_room uuid)
returns boolean language sql stable security definer set search_path = '' as $$
  select exists (select 1 from public.share_room_members m
                 where m.room_id = p_room and m.user_id = (select auth.uid()));
$$;

create policy "membros veem a sala" on public.share_rooms
  for select to authenticated using (public.share_is_member(id));
create policy "dono exclui a sala" on public.share_rooms
  for delete to authenticated using (owner_id = (select auth.uid()));
create policy "dono renomeia a sala" on public.share_rooms
  for update to authenticated using (owner_id = (select auth.uid())) with check (owner_id = (select auth.uid()));
create policy "membros veem membros" on public.share_room_members
  for select to authenticated using (public.share_is_member(room_id));
create policy "sair da sala" on public.share_room_members
  for delete to authenticated using (user_id = (select auth.uid()));

create or replace function public.share_new_token()
returns text language sql volatile set search_path = '' as $$
  select upper(translate(encode(extensions.gen_random_bytes(15), 'base64'), '+/=', 'XYZ'));
$$;

create or replace function public.share_create_room(p_name text)
returns public.share_rooms language plpgsql security definer set search_path = '' as $$
declare r public.share_rooms; meta jsonb;
begin
  if auth.uid() is null then raise exception 'not authenticated'; end if;
  select raw_user_meta_data into meta from auth.users where id = auth.uid();
  insert into public.share_rooms(name, owner_id, invite_token)
  values (trim(p_name), auth.uid(), public.share_new_token()) returning * into r;
  insert into public.share_room_members(room_id, user_id, display_name, avatar_url)
  values (r.id, auth.uid(), coalesce(meta->>'full_name', meta->>'name'), meta->>'avatar_url');
  return r;
end $$;

create or replace function public.share_join_room(p_token text)
returns public.share_rooms language plpgsql security definer set search_path = '' as $$
declare r public.share_rooms; meta jsonb;
begin
  if auth.uid() is null then raise exception 'not authenticated'; end if;
  select * into r from public.share_rooms where invite_token = upper(trim(p_token));
  if r.id is null then raise exception 'token inválido'; end if;
  select raw_user_meta_data into meta from auth.users where id = auth.uid();
  insert into public.share_room_members(room_id, user_id, display_name, avatar_url)
  values (r.id, auth.uid(), coalesce(meta->>'full_name', meta->>'name'), meta->>'avatar_url')
  on conflict (room_id, user_id) do update
    set display_name = excluded.display_name, avatar_url = excluded.avatar_url;
  return r;
end $$;

create or replace function public.share_regenerate_token(p_room uuid)
returns text language plpgsql security definer set search_path = '' as $$
declare t text;
begin
  update public.share_rooms set invite_token = public.share_new_token()
  where id = p_room and owner_id = auth.uid() returning invite_token into t;
  if t is null then raise exception 'apenas o dono pode gerar novo token'; end if;
  return t;
end $$;

create or replace function public.share_topic_member(p_topic text)
returns boolean language plpgsql stable security definer set search_path = '' as $$
begin
  if p_topic !~ '^room:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$' then
    return false;
  end if;
  return public.share_is_member(substring(p_topic from 6)::uuid);
end $$;

revoke execute on function public.share_create_room(text) from public, anon;
revoke execute on function public.share_join_room(text) from public, anon;
revoke execute on function public.share_regenerate_token(uuid) from public, anon;
revoke execute on function public.share_is_member(uuid) from public, anon;
revoke execute on function public.share_topic_member(text) from public, anon;
revoke execute on function public.share_new_token() from public, anon, authenticated;
grant execute on function public.share_create_room(text) to authenticated;
grant execute on function public.share_join_room(text) to authenticated;
grant execute on function public.share_regenerate_token(uuid) to authenticated;
grant execute on function public.share_is_member(uuid) to authenticated;
grant execute on function public.share_topic_member(text) to authenticated;
grant select, update, delete on public.share_rooms to authenticated;
grant select, delete on public.share_room_members to authenticated;

-- Realtime privado: só membros entram no canal "room:<uuid>"
create policy "share membros leem canal" on realtime.messages
  for select to authenticated
  using (realtime.messages.extension in ('broadcast', 'presence')
         and public.share_topic_member((select realtime.topic())));
create policy "share membros escrevem canal" on realtime.messages
  for insert to authenticated
  with check (realtime.messages.extension in ('broadcast', 'presence')
         and public.share_topic_member((select realtime.topic())));
