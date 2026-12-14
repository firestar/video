# Pinned patch tag: the kaiad builder caches floating tags (node:22-alpine stayed on 22.23.4).
FROM node:22.24.0-alpine AS builder
WORKDIR /app

COPY package.json package-lock.json ./
RUN npm ci

COPY . .

ARG NEXT_PUBLIC_API_URL
ENV NEXT_PUBLIC_API_URL=$NEXT_PUBLIC_API_URL

RUN npm run build

FROM node:22.24.0-alpine
WORKDIR /app
# Pull Alpine security updates even when the base layer is cached by the builder.
RUN apk upgrade --no-cache
ENV NODE_ENV=production
COPY --from=builder /app/package.json /app/package-lock.json ./
COPY --from=builder /app/node_modules ./node_modules
COPY --from=builder /app/.next ./.next
COPY --from=builder /app/public ./public
COPY --from=builder /app/next.config.ts ./next.config.ts

EXPOSE 3001
ENV HOSTNAME=0.0.0.0
CMD ["npm", "start"]
