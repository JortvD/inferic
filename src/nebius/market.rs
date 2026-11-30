use prost::Message;
use tonic::{Request, client::Grpc, codec::CompressionEncoding, codegen::http::uri::PathAndQuery};
use tonic_prost::ProstCodec;

use super::{PRICING, channel, price_microusd, wire::*};
use crate::provider::Error;

#[derive(Debug)]
pub struct Price {
    pub region: String,
    pub platform: String,
    pub gpu: String,
    pub timestamp: i64,
    pub microusd: u64,
}

#[derive(Clone, Message)]
struct SeriesRequest {
    #[prost(int64, tag = "2")]
    page_size: i64,
    #[prost(string, tag = "3")]
    page_token: String,
    #[prost(message, required, tag = "4")]
    filters: Filters,
    #[prost(message, required, tag = "5")]
    aggregation: Aggregation,
}

#[derive(Clone, Message)]
struct Filters {
    #[prost(message, required, tag = "2")]
    start_time: Timestamp,
    #[prost(message, required, tag = "3")]
    end_time: Timestamp,
}

#[derive(Clone, Message)]
struct Aggregation {
    #[prost(int32, tag = "1")]
    granularity: i32,
    #[prost(int32, tag = "2")]
    method: i32,
}

#[derive(Clone, Message)]
struct Series {
    #[prost(string, tag = "2")]
    title: String,
    #[prost(string, tag = "3")]
    region: String,
    #[prost(message, optional, tag = "4")]
    compute: Option<SpotCompute>,
    #[prost(string, tag = "5")]
    currency: String,
    #[prost(string, tag = "6")]
    unit: String,
    #[prost(message, repeated, tag = "7")]
    points: Vec<Point>,
}

#[derive(Clone, Message)]
struct Point {
    #[prost(message, optional, tag = "1")]
    timestamp: Option<Timestamp>,
    #[prost(string, tag = "2")]
    value: String,
}

fn gpu_hour(currency: &str, unit: &str) -> bool {
    currency.eq_ignore_ascii_case("usd") && unit.eq_ignore_ascii_case("GPU hour")
}

async fn pages<I, T>(path: &'static str, request: impl Fn(String) -> I) -> Result<Vec<T>, Error>
where
    I: Message + Send + Sync + 'static,
    T: Message + Default + std::fmt::Debug + Send + Sync + 'static,
{
    let mut grpc = Grpc::new(channel(PRICING)?).accept_compressed(CompressionEncoding::Gzip);
    let mut cursor = String::new();
    let mut results = Vec::new();
    for _ in 0..100 {
        let mut request = Request::new(request(cursor));
        request.set_timeout(std::time::Duration::from_secs(12));
        grpc.ready().await.map_err(|_| Error::Unavailable)?;
        let page: tonic::Response<Page<T>> = grpc
            .unary(
                request,
                PathAndQuery::from_static(path),
                ProstCodec::default(),
            )
            .await
            .map_err(|_| Error::Unavailable)?;
        let page = page.into_inner();
        results.extend(page.items);
        cursor = page.next_page_token;
        if cursor.is_empty() {
            return Ok(results);
        }
    }
    Err(Error::Unavailable)
}

pub async fn current() -> Result<Vec<Price>, Error> {
    let rows: Vec<SpotPrice> = pages(
        "/nebius.billing.v1alpha1.SpotPriceService/List",
        |page_token| List {
            parent_id: String::new(),
            page_size: 100,
            page_token,
        },
    )
    .await?;
    let timestamp = time::OffsetDateTime::now_utc().unix_timestamp();
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let price = row.price?;
            if !gpu_hour(&price.currency, &price.unit_title) {
                return None;
            }
            Some(Price {
                region: row.region,
                platform: row.compute_instance?.platform,
                gpu: row.title,
                timestamp,
                microusd: price_microusd(&price.value)?,
            })
        })
        .collect())
}

pub async fn history(start: i64, end: i64, quarter_hour: bool) -> Result<Vec<Price>, Error> {
    let rows: Vec<Series> = pages(
        "/nebius.billing.v1alpha1.SpotPriceService/ListSeries",
        |page_token| SeriesRequest {
            page_size: 30,
            page_token,
            filters: Filters {
                start_time: Timestamp { seconds: start },
                end_time: Timestamp { seconds: end },
            },
            aggregation: Aggregation {
                granularity: if quarter_hour { 1 } else { 2 },
                method: 2,
            },
        },
    )
    .await?;
    let mut prices = Vec::new();
    for row in rows {
        if !gpu_hour(&row.currency, &row.unit) {
            continue;
        }
        let Some(compute) = row.compute else { continue };
        prices.extend(row.points.into_iter().filter_map(|point| {
            Some(Price {
                region: row.region.clone(),
                platform: compute.platform.clone(),
                gpu: row.title.clone(),
                timestamp: point.timestamp?.seconds,
                microusd: price_microusd(&point.value)?,
            })
        }));
    }
    Ok(prices)
}
