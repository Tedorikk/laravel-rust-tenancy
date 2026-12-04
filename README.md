# laravel-tenancy

Multi-tenancy untuk [Laravel Rust](https://laravel.com/rust) (`laravel-rust` 0.2). Konsepnya mirip `stancl/tenancy` di Laravel PHP, tapi ditulis dengan API Laravel Rust.

- **Identifikasi tenant**: subdomain (`acme.sporta.id`), domain sendiri (`acme.co.id`), gabungan keduanya, path (`/acme/...`), atau header (`X-Tenant`).
- **Dua mode penyimpanan**:
  - `database`: satu database per tenant. Semua query di dalam request tenant (raw `db::query!`, query builder, model, migration) otomatis diarahkan ke database tenant itu.
  - `single`: semua tenant berbagi satu database, lalu data difilter dengan kolom `tenant_id`.
- **Job queue** otomatis berjalan sebagai tenant yang men-dispatch-nya.
- **Command**: `tenants:create`, `tenants:list`, `tenants:migrate`, `tenants:delete`.

## Instalasi

```bash
cargo add --path ../laravel-tenancy    # selama belum dipublikasikan ke crates.io
```

Daftarkan provider di `src/app.rs`, sekalian dengan migration yang dijalankan di database setiap tenant:

```rust
use laravel::Application;

laravel::db::migrations!(fn tenant_migrations = "database/migrations/tenant");

pub fn configure() -> laravel::foundation::ApplicationBuilder {
    Application::configure()
        .with_providers(|providers| {
            providers.add(
                tenancy::TenancyServiceProvider::new().tenant_migrations(tenant_migrations()),
            );
        })
        // ...
}
```

Tambahkan `database/migrations/tenant` ke `build.rs` supaya file migration baru terdeteksi:

```rust
fn main() {
    println!("cargo::rerun-if-changed=database/migrations");
    println!("cargo::rerun-if-changed=database/migrations/tenant");
}
```

Lalu buat tabel `tenants` di database pusat (central):

```bash
laravel migrate
```

## Konfigurasi (`.env`)

| Variabel | Default | Keterangan |
| --- | --- | --- |
| `TENANCY_IDENTIFICATION` | `subdomain` | `subdomain`, `domain`, `domain_or_subdomain`, `path`, `header` |
| `TENANCY_CENTRAL_DOMAINS` | host dari `APP_URL` | Domain milik aplikasi pusat, dipisah koma |
| `TENANCY_HEADER` | `X-Tenant` | Header untuk mode `header` |
| `TENANCY_MODE` | `database` | `database` atau `single` |
| `TENANCY_CENTRAL_CONNECTION` | koneksi default | Koneksi yang menyimpan tabel `tenants` |
| `TENANCY_DATABASE_URL` | `sqlite://storage/tenants/{database}.sqlite?mode=rwc` | Template URL database tenant |
| `TENANCY_DATABASE_PREFIX` | `tenant_` | Tenant `acme` → database `tenant_acme` |
| `TENANCY_MAX_CONNECTIONS` | `5` | Ukuran pool per tenant |
| `TENANCY_CREATE_DATABASE` | `true` | Jalankan `CREATE DATABASE` di PostgreSQL/MySQL |

Contoh untuk PostgreSQL:

```ini
APP_URL=https://sporta.id
TENANCY_CENTRAL_DOMAINS=sporta.id,localhost
TENANCY_DATABASE_URL=postgres://app:secret@127.0.0.1/{database}
```

Konfigurasi yang salah (misalnya `TENANCY_IDENTIFICATION=cookie`) membuat aplikasi gagal start, jadi kesalahannya ketahuan saat deploy, bukan saat ada request.

> Di production, Laravel hanya melayani host `APP_URL` beserta subdomainnya. Kalau tenant memakai domain sendiri, tambahkan domainnya ke trusted hosts (lihat dokumentasi middleware Laravel Rust).

## Route

Pasang `InitializeTenancy` hanya di route milik tenant. Untuk route pusat (landing page, pendaftaran, admin) bisa dipasang `PreventAccessFromTenantDomains`:

```rust
use laravel::prelude::*;
use tenancy::{CurrentTenant, InitializeTenancy, PreventAccessFromTenantDomains};

pub fn routes(route: &mut Router) {
    route.middleware(PreventAccessFromTenantDomains).group(|route| {
        route.get("/", home::show);
        route.get("/daftar", signup::create);
    });

    route.middleware(InitializeTenancy).group(|route| {
        route.get("/dashboard", dashboard::show);
        route.get("/peserta", peserta::index);
    });
}

pub async fn show(tenant: CurrentTenant) -> String {
    format!("Selamat datang di {}", tenant.name.as_deref().unwrap_or(&tenant.id))
}
```

Tenant yang tidak ditemukan mendapat `404`. Di dalam route tenant, `Peserta::query()...` dan `db::query!(...)` otomatis berjalan di database tenant. Database pusat tetap bisa diakses lewat `tenancy::central()?`.

## Mode `single` (satu database bersama)

Tambahkan kolom `tenant_id` di tabel milik tenant, lalu filter berdasarkan tenant aktif:

```rust
let peserta = Peserta::query()
    .filter(Peserta::tenant_id.eq(tenancy::id_or_fail()?))
    .get()
    .await?;
```

Laravel Rust belum punya *global scope*, jadi filter ini harus dipasang di setiap query. Kalau satu query lupa difilter, data antar-tenant bisa bocor. Kalau isolasi data penting, pakai mode `database`.

## Job queue

```rust
use laravel::queue::{IntoMiddleware, Queueable, job};

#[derive(Queueable)]
pub struct KirimEmailBib { pub peserta_id: i64 }

#[job]
impl KirimEmailBib {
    fn middleware(&self) -> impl IntoMiddleware {
        tenancy::tenant_aware        // ikut tenant yang men-dispatch
        // atau: tenancy::for_tenant(self.tenant_id.clone())
    }

    async fn handle(self) -> laravel::Result<()> {
        // query di sini berjalan di database tenant
        Ok(())
    }
}
```

## Menjalankan kode sebagai tenant

```rust
let tenant = tenancy::find_or_fail("acme").await?;
let total = tenancy::run_as(tenant, async {
    db::query!("SELECT COUNT(*) FROM peserta").scalar::<i64>().await
}).await??;

tenancy::run_for_each(|tenant| async move {
    // dijalankan sekali untuk setiap tenant
    Ok(())
}).await?;
```

Helper lainnya: `tenancy::current()`, `tenancy::id()`, `tenancy::initialized()`.

## Command

```bash
laravel tenants:create acme --name "Acme Run" --domain acme.co.id --data '{"plan":"pro"}'
laravel tenants:list
laravel tenants:migrate              # semua tenant
laravel tenants:migrate --tenant acme
laravel tenants:delete acme --force  # menghapus baris tenant, database-nya tidak dihapus
```

Atau dari kode: `tenancy::create(NewTenant::new("acme").name("Acme Run")).await?`. Fungsi ini membuat baris tenant dan database-nya; setelah itu jalankan `tenants:migrate --tenant acme`.

ID tenant hanya boleh berisi huruf kecil, angka, `-`, dan `_`, karena ID dipakai di subdomain dan nama database.

## Batasan saat ini

- Pencarian tenant memanggil database pusat di setiap request (belum ada cache).
- Cache, storage, dan session belum dipisah per tenant. Yang dipisah baru database dan job.
- `tenants:delete` tidak menghapus database tenant.
- Kode yang dijalankan dengan `tokio::spawn` biasa tidak membawa tenant. Gunakan `laravel::task::spawn`, yang tetap membawa ID tenant lewat `tenancy::id()`.

## Pengujian

```bash
cargo test
```

Ada 19 test: 7 unit test dan 12 integration test. Integration test menjalankan aplikasi Laravel Rust sungguhan dengan SQLite dan mencakup subdomain, domain, path, header, isolasi data antar-tenant, mode `single`, job queue, semua command, serta validasi konfigurasi.
