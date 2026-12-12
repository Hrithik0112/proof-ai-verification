FROM mcr.microsoft.com/playwright:v1.66.0-noble@sha256:34fd38488e4367bb217f88795119f8f07eb2822ee8684d7f24d3430945319bbe
WORKDIR /opt/proof
COPY package.json package-lock.json ./
RUN npm ci --ignore-scripts --no-audit --no-fund --registry=https://registry.npmjs.org/ && npm cache clean --force
ENV NODE_PATH=/opt/proof/node_modules
LABEL dev.proof.playwright="1.66.0"
