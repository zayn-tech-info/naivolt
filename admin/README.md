# Naivolt admin

Operator dashboard for the Rust API in `../backend-rs`. Next.js 16, Tailwind 4,
TanStack Query. Colours and type follow the app's palette (`../src/constants/colors.ts`).

## Run it

```sh
npm install
NEXT_PUBLIC_API_URL=http://localhost:5055/api/v1 \
NEXT_PUBLIC_GOOGLE_CLIENT_ID=<same web client id as the API's GOOGLE_CLIENT_ID> \
npm run dev -- -p 3100
```

The API only answers browsers on its CORS list, so add this dashboard's origin
to `CORS_ALLOWED_ORIGINS` on the API (for example `http://localhost:3100`, or
`https://admin.naivolt.com` alongside `https://www.naivolt.com` in production).
The API also needs `OPERATOR_TOTP_KEY` set, or setting up an authenticator fails.

## How access works

1. **Sign in with Google.** The address must be in `ADMIN_EMAILS` on the API or
   invited from the Team page. Anyone else sees "This account isn't an admin".
2. **Read freely.** Overview, Live activity, Orders and Suppliers only need step 1.
3. **Unlock to act.** Refunds, rechecks, supplier changes and the Team page need
   a six digit authenticator code. One code unlocks for 30 minutes. First-time
   admins set up their authenticator on the Authenticator page.

## Pages

| Page | What it shows | API |
|---|---|---|
| Overview | Revenue, balances, order health, volume chart, alerts | `GET /admin/overview`, `GET /admin/activity` |
| Orders | Search by reference or exact email; detail with recheck and refund | `GET /admin/orders`, `/admin/orders/:id`, `POST …/recheck`, `POST …/refund` |
| Live activity | Latest 200 orders and top-ups with filters | `GET /admin/activity` |
| Suppliers | Turn each number supplier on or off | `GET`/`PUT /admin/sell-settings` |
| Team | Invite and remove admins | `/admin/members` |
| Authenticator | Set up TOTP, lock or unlock | `/admin/operators`, `/admin/operator/session` |

The volume chart is built from the activity feed, which the API caps at 200
rows, so on a busy day it covers less than the chosen range and says so.
